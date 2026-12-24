//! Run a game on the interpreter and save pictures of it, for development:
//!
//! ```text
//! cargo run --release -p hoist-sms --example run_sms -- game.sms out 60 300 600
//! ```
//!
//! saves `out-60.png` and so on, one for each frame number given.
//! `HOIST_PRESS=frame:mask[-frames][,...]` holds controller 1's buttons, in
//! the order of `BUTTONS`, from each frame given, for 5 frames or as many as
//! given. `HOIST_WAV=<file.wav>` saves the sound. `HOIST_SAVE=<file>` is the
//! cartridge's RAM: read at the start, if it is there, and written at the end.

use hoist_sms::Console;
use std::io::BufWriter;

fn save_png(path: &str, (pixels, width, height): (&[u8], usize, usize)) {
    let file = BufWriter::new(std::fs::File::create(path).expect("creating the picture"));
    let mut png = png::Encoder::new(file, width as u32, height as u32);
    png.set_color(png::ColorType::Rgba);
    png.set_depth(png::BitDepth::Eight);
    let mut w = png.write_header().expect("writing the picture");
    w.write_image_data(pixels).expect("writing the picture");
}

/// `samples` as a WAV file of 16-bit stereo.
fn wav(samples: &[f32]) -> Vec<u8> {
    let rate = hoist_sms::psg::SAMPLE_RATE;
    let size = samples.len() as u32 * 2;
    let mut out = b"RIFF".to_vec();
    out.extend((36 + size).to_le_bytes());
    out.extend(b"WAVEfmt \x10\0\0\0\x01\0\x02\0");
    out.extend(rate.to_le_bytes());
    out.extend((rate * 4).to_le_bytes());
    out.extend(b"\x04\0\x10\0data");
    out.extend(size.to_le_bytes());
    for s in samples {
        out.extend(((s.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes());
    }
    out
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [rom, out, frames @ ..] = &args[..] else {
        eprintln!("usage: run <rom> <out> <frame>...");
        std::process::exit(2);
    };
    let frames: Vec<u32> = frames.iter().map(|f| f.parse().expect("a frame")).collect();
    let presses: Vec<(u32, u32, u8)> = std::env::var("HOIST_PRESS")
        .unwrap_or_default()
        .split(',')
        .filter_map(|p| {
            let (at, rest) = p.split_once(':')?;
            let (mask, len) = rest.split_once('-').unwrap_or((rest, "5"));
            let at: u32 = at.parse().ok()?;
            Some((at, at + len.parse::<u32>().ok()?, mask.parse().ok()?))
        })
        .collect();
    let rom = std::fs::read(rom).expect("reading the ROM");
    let mut console = Console::new(&rom).unwrap_or_else(|e| panic!("{e}"));
    println!("{:?}", console.header);
    let save = std::env::var("HOIST_SAVE").ok();
    if let Some(ram) = save.as_ref().and_then(|path| std::fs::read(path).ok()) {
        console.machine.cart.ram.copy_from_slice(&ram);
    }
    let wanted = std::env::var("HOIST_WAV").ok();
    let mut sound = Vec::new();
    for f in 1..=frames.iter().max().copied().unwrap_or(0) {
        let held = |&&(from, to, _): &&(u32, u32, u8)| (from..to).contains(&f);
        let mask = presses.iter().filter(held).fold(0, |m, p| m | p.2);
        console.set_buttons(0, mask);
        console.run_frame().unwrap_or_else(|e| panic!("{e}"));
        if wanted.is_some() {
            sound.extend(&console.machine.psg.samples);
        }
        if frames.contains(&f) {
            save_png(&format!("{out}-{f}.png"), console.machine.vdp.picture());
        }
    }
    if let Some(path) = save {
        std::fs::write(path, &console.machine.cart.ram).expect("writing the cartridge's RAM");
    }
    if let Some(path) = wanted {
        std::fs::write(path, wav(&sound)).expect("writing the sound");
    }
}
