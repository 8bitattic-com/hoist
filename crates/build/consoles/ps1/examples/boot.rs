//! Development tool: boot a disc (or a `PS-X EXE`) through the interpreter
//! and save pictures of it.
//!
//! ```text
//! cargo run --release -p hoist-ps1-build --example boot -- <bios> <game.cue|game.m3u|program.exe> [frames] [out-dir]
//! ```
//!
//! Saves `frame-NNNNN.png` every 60 frames and at the end, and `vram.png`,
//! into `out-dir` (default `target/ps1-boot`), and prints what the game
//! printed. `CDROM_DEBUG=1` logs the drive's commands and interrupts, and
//! DMA other than the GPU's. For a game on several discs (an `.m3u`),
//! `SWAP=<frame>:<disc>,…` changes discs before those frames (discs from
//! 1; 0 opens the lid and leaves it open), and `PRESS=<frame>:<mask>,…`
//! holds buttons from those frames. `AUDIO=<file.wav>` saves the sound.

use hoist_ps1::cpu::{Exe, Progress};
use hoist_ps1::disc::BootPack;
use hoist_test_roms::{write_png, write_wav};
use std::path::{Path, PathBuf};
use std::time::Instant;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 2 {
        eprintln!("usage: boot <bios> <game.cue|game.m3u|program.exe> [frames] [out-dir]");
        std::process::exit(2);
    }
    let bios = std::fs::read(&args[0]).expect("bios");
    let frames: u32 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(600);
    let out = PathBuf::from(args.get(3).cloned().unwrap_or("target/ps1-boot".into()));
    std::fs::create_dir_all(&out).expect("out dir");
    let input = Path::new(&args[1]);
    let (mut ps1, exe) = if let Some(cues) = hoist_ps1_build::disc::cue_sheets(&[input.into()]) {
        let mut discs = Vec::new();
        let mut images = Vec::new();
        for cue in cues.expect("playlist") {
            let (disc, data) = hoist_ps1_build::disc::read_cue(&cue).expect("disc");
            if let Some((path, exe)) = hoist_ps1_build::disc::boot_exe(&data) {
                eprintln!(
                    "boot program {path}: entry {:#x}, {} bytes at {:#x}",
                    exe.pc,
                    exe.data.len(),
                    exe.addr
                );
            }
            discs.push(disc);
            images.push(data);
        }
        let parts: Vec<&[u8]> = images.iter().map(Vec::as_slice).collect();
        let pack = BootPack { bios, discs }.write(&parts);
        (hoist_ps1::core::boot(&pack).expect("boot"), None)
    } else {
        let exe = Exe::parse(&std::fs::read(input).expect("exe")).expect("a PS-X EXE");
        let machine = hoist_ps1::machine::Machine::new(bios, Default::default(), 0);
        (hoist_ps1::Ps1::new(machine), Some(exe))
    };
    // `<frame>:<value>,…` from an environment variable.
    let events = |name: &str| -> Vec<(u32, u32)> {
        std::env::var(name)
            .unwrap_or_default()
            .split(',')
            .filter_map(|e| {
                let (f, v) = e.split_once(':')?;
                Some((f.trim().parse().ok()?, v.trim().parse().ok()?))
            })
            .collect()
    };
    let swaps = events("SWAP");
    let presses = events("PRESS");
    ps1.exe = exe;
    ps1.tty = true;
    ps1.machine.cdrom.debug = std::env::var_os("CDROM_DEBUG").is_some();
    let audio = std::env::var_os("AUDIO");
    let mut samples: Vec<f32> = Vec::new();
    let t = Instant::now();
    for f in 0..frames {
        for &(_, disc) in swaps.iter().filter(|e| e.0 == f) {
            eprintln!("frame {f}: disc {disc}");
            ps1.machine.insert(disc.checked_sub(1).map(|d| d as usize));
        }
        if let Some(&(_, mask)) = presses.iter().rev().find(|e| e.0 <= f) {
            ps1.machine.sio.pads[0].set_buttons(mask);
        }
        match ps1.run_frame() {
            Ok(Progress::Frame) => {
                if audio.is_some() {
                    samples.extend(ps1.machine.spu.take_samples());
                }
            }
            Ok(Progress::Media) => unreachable!("an image never waits"),
            Err(e) => {
                eprintln!("frame {f}: {e}");
                break;
            }
        }
        if f % 60 == 59 || f + 1 == frames {
            let (rgba, w, h) = ps1.machine.gpu.frame();
            write_png(out.join(format!("frame-{f:05}.png")), rgba, w, h).expect("png");
        }
    }
    {
        let vram = &ps1.machine.gpu.vram;
        let rgba: Vec<u8> = vram
            .iter()
            .flat_map(|&c| {
                let e = |v: u16| ((v & 31) << 3) as u8;
                [e(c), e(c >> 5), e(c >> 10), 255]
            })
            .collect();
        write_png(out.join("vram.png"), &rgba, 1024, 512).expect("png");
    }
    if let Some(path) = &audio {
        write_wav(path, &samples, hoist_ps1::spu::SAMPLE_RATE).expect("wav");
    }
    let secs = t.elapsed().as_secs_f64();
    eprintln!(
        "{frames} frames in {secs:.1}s ({:.1} fps), pc {:#010x}, {} cycles",
        frames as f64 / secs,
        ps1.pc,
        ps1.machine.clock
    );
    print!("{}", String::from_utf8_lossy(&ps1.machine.tty));
}
