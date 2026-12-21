//! Run an N64 ROM on the interpreter for some frames and save the last
//! frame: `cargo run --release -p hoist-n64 --example run -- game.z64 [frames] [out.png]`.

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
    let mut n64 = N64::new(Machine::new(rom)?);
    let start = std::time::Instant::now();
    for f in 0..frames {
        if let Err(e) = n64.run_frame() {
            eprintln!("frame {f}: {e}");
            break;
        }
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
    let file = std::fs::File::create(&out).map_err(|e| e.to_string())?;
    let mut enc = png::Encoder::new(std::io::BufWriter::new(file), w, h);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    let mut wr = enc.write_header().map_err(|e| e.to_string())?;
    wr.write_image_data(&m.vi.pixels)
        .map_err(|e| e.to_string())?;
    eprintln!("{w}x{h} frame in {out}");
    Ok(())
}
