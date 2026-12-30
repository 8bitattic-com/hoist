//! Run an N64 ROM on the interpreter for some frames and save the last
//! frame: `cargo run --release -p hoist-n64 --example run -- game.z64 [frames] [out.png]`.
//!
//! With `HOIST_HASH` set, it also prints a hash of every frame shown and
//! of RDRAM at the end: what to compare when a change must not alter what
//! the console does. `HOIST_THREADS=n` runs parallel work on `n` threads
//! (1 by default); what is drawn must not change with it. `HOIST_SAVE=file`
//! starts with the cart's save memory from that file, if it is there, and
//! writes it back when the game changed it; `HOIST_PAK=file` does the same
//! with the first controller's Controller Pak.

use hoist_n64::N64;
use hoist_n64::cart::{Cic, Header, normalize};
use hoist_n64::machine::Machine;

fn main() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let path = args.first().ok_or("usage: run <rom> [frames] [out.png]")?;
    let frames: u32 = args.get(1).and_then(|a| a.parse().ok()).unwrap_or(60);
    let out = args.get(2).cloned().unwrap_or_else(|| "frame.png".into());
    let rom = std::fs::read(path).map_err(|e| format!("{path}: {e}"))?;
    let rom: &'static [u8] = normalize(&rom).ok_or("not an N64 image")?.leak();
    let h = Header::parse(rom).ok_or("no header")?;
    eprintln!(
        "{:?} {} entry {:#x} cic {:?} region {:?}",
        h.title,
        h.code,
        h.entry,
        Cic::detect(rom),
        h.region()
    );
    let threads = std::env::var("HOIST_THREADS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1);
    hoist_core::jobs::set_threads(threads);
    let mut n64 = N64::new(Machine::new(rom)?);
    let save = std::env::var_os("HOIST_SAVE");
    if let (Some(f), Some(s)) = (&save, &mut n64.machine.save)
        && let Ok(bytes) = std::fs::read(f)
    {
        let n = bytes.len().min(s.data.len());
        s.data[..n].copy_from_slice(&bytes[..n]);
    }
    let pak_file = std::env::var_os("HOIST_PAK");
    if let Some(bytes) = pak_file.as_ref().and_then(|f| std::fs::read(f).ok()) {
        let pak = &mut n64.machine.si.pads[0].pak.data;
        let n = bytes.len().min(pak.len());
        pak[..n].copy_from_slice(&bytes[..n]);
    }
    let start = std::time::Instant::now();
    let hashing = std::env::var_os("HOIST_HASH").is_some();
    let mix = |h: u64, bytes: &[u8]| {
        bytes
            .iter()
            .fold(h, |h, &b| (h ^ b as u64).wrapping_mul(0x100_0000_01b3))
    };
    let mut frames_hash = 0xcbf2_9ce4_8422_2325u64;
    // `HOIST_DUMP=dir:n` saves every nth frame as dir/<frame>.png.
    let dump = std::env::var("HOIST_DUMP").ok().and_then(|v| {
        let (dir, n) = v.rsplit_once(':')?;
        Some((dir.to_string(), n.parse::<u32>().ok()?.max(1)))
    });
    // `HOIST_PRESS=frame:mask[,...]` holds controller 1's buttons (as
    // hoist_input_buttons numbers them) for 5 frames from each frame given.
    let presses: Vec<(u32, u32)> = std::env::var("HOIST_PRESS")
        .unwrap_or_default()
        .split(',')
        .filter_map(|p| {
            let (f, m) = p.split_once(':')?;
            Some((f.parse().ok()?, m.parse().ok()?))
        })
        .collect();
    for f in 0..frames {
        n64.machine.si.pads[0].buttons = presses
            .iter()
            .filter(|&&(at, _)| (at..at + 5).contains(&f))
            .fold(0, |m, &(_, b)| m | b);
        if let Err(e) = n64.run_frame() {
            eprintln!("frame {f}: {e}");
            break;
        }
        if hashing {
            frames_hash = mix(frames_hash, &n64.machine.vi.pixels);
        }
        if let Some((dir, every)) = &dump
            && (f + 1) % every == 0
        {
            let vi = &n64.machine.vi;
            save_png(
                &format!("{dir}/{:05}.png", f + 1),
                vi.width,
                vi.height,
                &vi.pixels,
            )?;
        }
    }
    if let (Some(f), Some(s)) = (&save, &n64.machine.save)
        && s.dirty
    {
        std::fs::write(f, &s.data).map_err(|e| e.to_string())?;
        eprintln!("the game saved: {:?}", s.kind);
    }
    let pak = &n64.machine.si.pads[0].pak;
    if let Some(f) = pak_file.filter(|_| pak.dirty) {
        std::fs::write(f, &pak.data).map_err(|e| e.to_string())?;
        eprintln!("the game wrote to the Controller Pak");
    }
    if hashing {
        let rdram = mix(0xcbf2_9ce4_8422_2325, &n64.machine.rdram[..]);
        eprintln!("hash: frames {frames_hash:016x} rdram {rdram:016x}");
    }
    let m = &n64.machine;
    eprintln!(
        "pc {:#x}, {} cycles in {:?}; mi {:#x}/{:#x}; vi ctrl {:#x} origin {:#x} width {}",
        n64.pc,
        m.clock,
        start.elapsed(),
        m.mi_intr,
        m.mi_mask,
        m.vi.regs[0],
        m.vi.regs[1],
        m.vi.regs[2]
    );
    eprintln!(
        "sp status {:#x} pc {:#x}; dp {} commands, current {:#x} end {:#x}; ai out {} samples",
        m.sp.status,
        m.sp.pc,
        m.dp.commands,
        m.dp.current,
        m.dp.end,
        m.ai.out.len()
    );
    if std::env::var_os("RSP_DIS").is_some() {
        // The RSP's code around its PC.
        let pc = m.sp.pc;
        for a in (pc.saturating_sub(0x40)..pc + 0x40).step_by(4) {
            let w = u32::from_be_bytes(m.sp.imem[a as usize..a as usize + 4].try_into().unwrap());
            eprintln!("  {a:03x}: {w:08x} {}", hoist_isa_rsp::decode_asm(a, w));
        }
        eprintln!("  regs {:x?}", m.rsp.regs.values());
    }
    if !m.tty.is_empty() {
        eprintln!("tty: {}", String::from_utf8_lossy(&m.tty));
    }
    let (w, h) = (m.vi.width, m.vi.height);
    save_png(&out, w, h, &m.vi.pixels)?;
    eprintln!("{w}x{h} frame in {out}");
    Ok(())
}

fn save_png(path: &str, w: u32, h: u32, pixels: &[u8]) -> Result<(), String> {
    let file = std::fs::File::create(path).map_err(|e| format!("{path}: {e}"))?;
    let mut enc = png::Encoder::new(std::io::BufWriter::new(file), w, h);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    let mut wr = enc.write_header().map_err(|e| e.to_string())?;
    wr.write_image_data(pixels).map_err(|e| e.to_string())
}
