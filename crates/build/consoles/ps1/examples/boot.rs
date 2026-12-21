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
    let (mut ps1, exe) = if let Some(cues) = hoist_ps1_build::disc::cue_sheets(&[input]) {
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
            write_png(&out.join(format!("frame-{f:05}.png")), rgba, w, h);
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
        write_png(&out.join("vram.png"), &rgba, 1024, 512);
    }
    if let Some(path) = &audio {
        write_wav(Path::new(path), &samples);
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

/// 16-bit stereo PCM at the SPU's rate.
fn write_wav(path: &Path, samples: &[f32]) {
    let data: Vec<u8> = samples
        .iter()
        .flat_map(|s| ((s.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes())
        .collect();
    let rate = hoist_ps1::spu::SAMPLE_RATE;
    let mut wav = b"RIFF".to_vec();
    wav.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes());
    wav.extend_from_slice(&rate.to_le_bytes());
    wav.extend_from_slice(&(rate * 4).to_le_bytes());
    wav.extend_from_slice(&4u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&(data.len() as u32).to_le_bytes());
    wav.extend_from_slice(&data);
    std::fs::write(path, wav).expect("wav");
}

/// An uncompressed PNG.
fn write_png(path: &Path, rgba: &[u8], w: u32, h: u32) {
    fn crc(data: &[u8]) -> u32 {
        let mut c = !0u32;
        for &b in data {
            c ^= b as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 {
                    0xEDB8_8320 ^ (c >> 1)
                } else {
                    c >> 1
                };
            }
        }
        !c
    }
    fn chunk(out: &mut Vec<u8>, kind: &[u8], data: &[u8]) {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let start = out.len();
        out.extend_from_slice(kind);
        out.extend_from_slice(data);
        let c = crc(&out[start..]);
        out.extend_from_slice(&c.to_be_bytes());
    }
    let mut raw = Vec::new();
    for row in rgba.chunks((w * 4) as usize) {
        raw.push(0);
        raw.extend_from_slice(row);
    }
    let mut z = vec![0x78, 0x01];
    for (i, block) in raw.chunks(65535).enumerate() {
        let last = (i + 1) * 65535 >= raw.len();
        z.push(last as u8);
        z.extend_from_slice(&(block.len() as u16).to_le_bytes());
        z.extend_from_slice(&(!(block.len() as u16)).to_le_bytes());
        z.extend_from_slice(block);
    }
    let (mut a, mut b) = (1u32, 0u32);
    for &x in &raw {
        a = (a + x as u32) % 65521;
        b = (b + a) % 65521;
    }
    z.extend_from_slice(&(b << 16 | a).to_be_bytes());
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&w.to_be_bytes());
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    chunk(&mut png, b"IHDR", &ihdr);
    chunk(&mut png, b"IDAT", &z);
    chunk(&mut png, b"IEND", &[]);
    std::fs::write(path, png).expect("png");
}
