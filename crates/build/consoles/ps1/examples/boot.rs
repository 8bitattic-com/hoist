//! Development tool: boot a disc (or a `PS-X EXE`) through the interpreter
//! and save pictures of it.
//!
//! ```text
//! cargo run --release -p hoist-ps1-build --example boot -- <bios> <game.cue|program.exe> [frames] [out-dir]
//! ```
//!
//! Saves `frame-NNNNN.png` every 60 frames and at the end, and `vram.png`,
//! into `out-dir` (default `target/ps1-boot`), and prints what the game
//! printed. `CDROM_DEBUG=1` logs the drive's commands and interrupts, and
//! DMA other than the GPU's.

use hoist_ps1::cpu::{Exe, Progress};
use hoist_ps1::disc::BootPack;
use std::path::{Path, PathBuf};
use std::time::Instant;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 2 {
        eprintln!("usage: boot <bios> <game.cue|program.exe> [frames] [out-dir]");
        std::process::exit(2);
    }
    let bios = std::fs::read(&args[0]).expect("bios");
    let frames: u32 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(600);
    let out = PathBuf::from(args.get(3).cloned().unwrap_or("target/ps1-boot".into()));
    std::fs::create_dir_all(&out).expect("out dir");
    let input = Path::new(&args[1]);
    let (mut ps1, exe) = if input
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("cue"))
    {
        let (disc, data) = hoist_ps1_build::disc::read_cue(input).expect("disc");
        if let Some((path, exe)) = hoist_ps1_build::disc::boot_exe(&data) {
            eprintln!(
                "boot program {path}: entry {:#x}, {} bytes at {:#x}",
                exe.pc,
                exe.data.len(),
                exe.addr
            );
        }
        let pack = BootPack { bios, disc }.write(&data);
        (hoist_ps1::core::boot(&pack).expect("boot"), None)
    } else {
        let exe = Exe::parse(&std::fs::read(input).expect("exe")).expect("a PS-X EXE");
        let ps1 = hoist_ps1::Ps1::new(hoist_ps1::machine::Machine::new(bios, None));
        (ps1, Some(exe))
    };
    ps1.exe = exe;
    ps1.tty = true;
    ps1.machine.cdrom.debug = std::env::var_os("CDROM_DEBUG").is_some();
    let t = Instant::now();
    for f in 0..frames {
        match ps1.run_frame() {
            Ok(Progress::Frame) => {}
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
    let secs = t.elapsed().as_secs_f64();
    eprintln!(
        "{frames} frames in {secs:.1}s ({:.1} fps), pc {:#010x}, {} cycles",
        frames as f64 / secs,
        ps1.pc,
        ps1.machine.clock
    );
    print!("{}", String::from_utf8_lossy(&ps1.machine.tty));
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
