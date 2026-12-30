//! Run a game on the interpreter and save pictures of it, for development:
//!
//! ```text
//! cargo run --release -p hoist-sms --example run_sms -- game.sms out 60 300 600
//! ```
//!
//! saves `out-60.png` and so on, one for each frame number given.
//! `HOIST_PRESS` holds buttons ([`presses`]). `HOIST_WAV=<file.wav>` saves the
//! sound. `HOIST_SAVE=<file>` is the cartridge's RAM: read at the start, if it
//! is there, and written at the end.

use hoist_sms::Console;
use hoist_test_roms::{presses, write_png, write_wav};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [rom, out, frames @ ..] = &args[..] else {
        eprintln!("usage: run <rom> <out> <frame>...");
        std::process::exit(2);
    };
    let frames: Vec<u32> = frames.iter().map(|f| f.parse().expect("a frame")).collect();
    let presses = presses();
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
        console.set_buttons(0, presses(f) as u8);
        console.run_frame().unwrap_or_else(|e| panic!("{e}"));
        if wanted.is_some() {
            sound.extend(&console.machine.psg.samples);
        }
        if frames.contains(&f) {
            let (pixels, width, height) = console.machine.vdp.picture();
            write_png(
                format!("{out}-{f}.png"),
                pixels,
                width as u32,
                height as u32,
            )
            .expect("writing the picture");
        }
    }
    if let Some(path) = save {
        std::fs::write(path, &console.machine.cart.ram).expect("writing the cartridge's RAM");
    }
    if let Some(path) = wanted {
        write_wav(path, &sound, hoist_sms::psg::SAMPLE_RATE).expect("writing the sound");
    }
}
