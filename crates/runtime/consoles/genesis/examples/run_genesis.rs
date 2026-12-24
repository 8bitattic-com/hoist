//! Run a Mega Drive ROM on the interpreter for some frames and save the last:
//! `cargo run --release -p hoist-genesis --example run_genesis -- game.md [frames] [out.png]`.
//!
//! - `HOIST_DUMP=dir:n` saves every nth frame as `dir/<frame>.png`.
//! - `HOIST_PRESS=frame:mask[,...]` holds controller 1's buttons (as
//!   `hoist_input_buttons` numbers them) for 5 frames from each frame given,
//!   or `frame:mask:length`.
//! - `HOIST_WAV=file.wav` saves the sound.

use hoist_core::GameCore;
use hoist_genesis::GenesisCore;
use std::io::Write;

fn main() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let path = args.first().ok_or("usage: run <rom> [frames] [out.png]")?;
    let frames: u32 = args.get(1).and_then(|a| a.parse().ok()).unwrap_or(60);
    let out = args.get(2).cloned().unwrap_or_else(|| "frame.png".into());
    let rom = std::fs::read(path).map_err(|e| format!("{path}: {e}"))?;
    let mut core = GenesisCore::new(rom.leak(), String::new())?;
    let dump = std::env::var("HOIST_DUMP").ok().and_then(|v| {
        let (dir, n) = v.rsplit_once(':')?;
        Some((dir.to_string(), n.parse::<u32>().ok()?.max(1)))
    });
    let presses: Vec<(u32, u32, u32)> = std::env::var("HOIST_PRESS")
        .unwrap_or_default()
        .split(',')
        .filter_map(|p| {
            let mut p = p.split(':').map(|v| v.parse().ok());
            Some((p.next()??, p.next()??, p.next().flatten().unwrap_or(5)))
        })
        .collect();
    let start = std::time::Instant::now();
    let mut sound: Vec<f32> = Vec::new();
    for f in 0..frames {
        let held = presses
            .iter()
            .filter(|&&(at, _, n)| (at..at + n).contains(&f))
            .fold(0, |m, &(_, b, _)| m | b);
        core.set_buttons(0, held);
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
        let wav = wav(&sound, core.info().audio.sample_rate);
        std::fs::File::create(path)
            .and_then(|mut f| f.write_all(&wav))
            .map_err(|e| e.to_string())?;
    }
    save_png(&out, &core)
}

fn save_png(path: &str, core: &GenesisCore) -> Result<(), String> {
    let (pixels, w, h) = core.video();
    let file = std::fs::File::create(path).map_err(|e| format!("{path}: {e}"))?;
    let mut png = png::Encoder::new(std::io::BufWriter::new(file), w, h);
    png.set_color(png::ColorType::Rgba);
    png.set_depth(png::BitDepth::Eight);
    let mut writer = png.write_header().map_err(|e| e.to_string())?;
    writer.write_image_data(pixels).map_err(|e| e.to_string())
}

/// A WAV file of 16-bit stereo samples.
fn wav(sound: &[f32], rate: u32) -> Vec<u8> {
    let len = sound.len() as u32 * 2;
    let mut out = Vec::new();
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&[1, 0, 2, 0]);
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&(rate * 4).to_le_bytes());
    out.extend_from_slice(&[4, 0, 16, 0]);
    out.extend_from_slice(b"data");
    out.extend_from_slice(&len.to_le_bytes());
    for v in sound {
        out.extend_from_slice(&((v * 32767.0) as i16).to_le_bytes());
    }
    out
}
