//! PeterLemon's N64 tests, run when present in `test-roms/n64/`. Fetch them
//! with `scripts/fetch-test-roms.sh` (they are not committed).
//!
//! Each test draws its cases' results, PASS in green and FAIL in red, and
//! comes with a screenshot of them. Some screenshots come from slightly
//! different builds of their test, with rows a few pixels apart, and some
//! show the picture line-doubled or a few lines more than the video range
//! covers. So a test's frame must show as much green and red as the same
//! lines of its screenshot (scaled to its height), except for the
//! tests listed as known to differ. A test also fails if a known
//! difference now matches, so the list stays current.

use hoist_n64::N64;
use hoist_n64::cart::normalize;
use hoist_n64::machine::Machine;
use std::path::{Path, PathBuf};

fn dir() -> PathBuf {
    std::env::var_os("HOIST_TEST_ROMS")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../../test-roms"))
        .join("n64")
}

/// RGB pixels of a PNG, with its size.
fn read_png(path: &Path) -> (Vec<[u8; 3]>, u32, u32) {
    let bytes = std::fs::read(path).expect("png");
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().expect("png header");
    let mut buf = vec![0; reader.output_buffer_size().expect("png size")];
    let info = reader.next_frame(&mut buf).expect("png data");
    let n = info.color_type.samples();
    let px = buf[..info.buffer_size()]
        .chunks_exact(n)
        .map(|p| [p[0], p[1], p[2]])
        .collect();
    (px, info.width, info.height)
}

/// How many green (PASS) and red (FAIL, and headers) pixels `px` has.
fn colours<'a>(px: impl Iterator<Item = &'a [u8]>) -> (usize, usize) {
    let (mut green, mut red) = (0, 0);
    for p in px {
        let (r, g, b) = (p[0], p[1], p[2]);
        if g >= 0xC0 && r < 0x40 && b < 0x40 {
            green += 1;
        }
        if r >= 0xC0 && g < 0x40 && b < 0x40 {
            red += 1;
        }
    }
    (green, red)
}

/// Run `rom` for `frames` frames, and compare its green and red with
/// `png`'s: `Ok` when they match, else both counts.
fn check(rom: &Path, png: &Path, frames: u32) -> Result<(), String> {
    let bytes = std::fs::read(rom).map_err(|e| e.to_string())?;
    let rom: &'static [u8] = normalize(&bytes).ok_or("not an N64 image")?.leak();
    let mut n64 = N64::new(Machine::new(rom)?);
    for f in 0..frames {
        n64.run_frame().map_err(|e| format!("frame {f}: {e}"))?;
    }
    let vi = &n64.machine.vi;
    let (want, w, h) = read_png(png);
    if vi.width != w {
        return Err(format!(
            "{}x{} frame, {w}x{h} screenshot",
            vi.width, vi.height
        ));
    }
    // A line-doubled screenshot has twice the lines.
    let scale = ((h as f64 / vi.height as f64).round() as usize).max(1);
    let (g, r) = colours(vi.pixels.as_chunks::<4>().0.iter().map(|p| &p[..]));
    // Screenshots can show a few more lines than the video range does: count only ours.
    let lines = (vi.height as usize * scale).min(h as usize);
    let (wg, wr) = colours(want[..lines * w as usize].iter().map(|p| &p[..]));
    if (g * scale, r * scale) == (wg, wr) {
        Ok(())
    } else {
        Err(format!(
            "green {g} and red {r} (x{scale}); the screenshot has {wg} and {wr}"
        ))
    }
}

/// Every test ROM under `sub` that has a screenshot beside it, by its path from `sub`.
fn tests(sub: &str) -> Vec<(String, PathBuf, PathBuf)> {
    fn walk(d: &Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(d) else {
            return;
        };
        for e in entries.flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(&p, out);
            } else if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("n64")) {
                out.push(p);
            }
        }
    }
    let root = dir().join(sub);
    let mut roms = Vec::new();
    walk(&root, &mut roms);
    roms.sort();
    roms.into_iter()
        .filter_map(|rom| {
            let png = rom.with_extension("png");
            let name = rom.strip_prefix(&root).ok()?.display().to_string();
            png.exists().then_some((name, rom, png))
        })
        .collect()
}

/// Run every test under `sub` for `frames` frames; those in `known` must
/// differ from their screenshots, and the rest must match.
fn suite(sub: &str, frames: u32, known: &[&str]) {
    let all = tests(sub);
    if all.is_empty() {
        eprintln!(
            "skipping {sub}: no tests in {} (run scripts/fetch-test-roms.sh)",
            dir().display()
        );
        return;
    }
    for k in known {
        assert!(all.iter().any(|(n, ..)| n == k), "{sub}: {k} is not a test");
    }
    let mut wrong = Vec::new();
    for (name, rom, png) in &all {
        let result = check(rom, png, frames);
        let matched = result.is_ok();
        eprintln!("{sub}/{name}: {result:?}");
        if matched == known.contains(&name.as_str()) {
            wrong.push(format!("{name}: {result:?}"));
        }
    }
    assert!(
        wrong.is_empty(),
        "{sub}: {} wrong:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

#[test]
fn cpu() {
    suite("CPUTest/CPU", 60, &[]);
}

#[test]
fn cop1() {
    suite("CPUTest/CP1", 60, &[]);
}

#[test]
fn cop0() {
    suite("CPUTest/CP0", 60, &[]);
}

#[test]
fn exceptions() {
    suite(
        "CPUTest/Exceptions",
        60,
        &[
            // An exception in a delay slot stops the game as illegal.
            "Syscall/ExceptionSyscallDelay.n64",
            "Syscall/ExceptionSyscallDelay2.n64",
            "Trap/ExceptionTEQDelay.n64",
            // TLB misses and unaligned accesses raise no exception.
            "TLB/ExceptionTLBReadMiss.n64",
            "TLB/ExceptionTLBReadMissDelay.n64",
            "TLB/ExceptionTLBReadMissNested.n64",
            "TLB/ExceptionTLBReadMissNestedDelay.n64",
            "TLB/ExceptionTLBWriteMiss.n64",
            "TLB/ExceptionTLBWriteMissDelay.n64",
            "Unaligned/ExceptionUnaligned.n64",
            "Unaligned/ExceptionUnalignedDelay.n64",
        ],
    );
}

#[test]
fn pi_dma() {
    suite("CPUTest/DMAAlignment-PI-cart", 60, &[]);
}

#[test]
fn framebuffer() {
    suite("FrameBuffer", 60, &[]);
}

#[test]
fn hello_world() {
    suite("HelloWorld", 60, &[]);
}

#[test]
fn interrupt() {
    suite("Interrupt", 60, &[]);
}

#[test]
fn rsp() {
    suite(
        "RSPTest",
        60,
        &[
            // LWV, and the reserved vector opcodes, which accumulate on a
            // console: microcode doesn't use them.
            "CP2/LOADSTORE/LWV/RSPCP2LWV.N64",
            "CP2/RESERVED/V073/RSPCP2V073.N64",
            "CP2/RESERVED/VACC/RSPCP2VACC.N64",
            "CP2/RESERVED/VEXTN/RSPCP2VEXTN.N64",
            "CP2/RESERVED/VEXTQ/RSPCP2VEXTQ.N64",
            "CP2/RESERVED/VEXTT/RSPCP2VEXTT.N64",
            "CP2/RESERVED/VMULQ/RSPCP2VMULQ.N64",
            "CP2/RESERVED/VSAC/RSPCP2VSAC.N64",
            // DMA rows with skips that aren't whole doublewords, and the
            // registers after a DMA.
            "DMAAlignment-SP/DMAAlignment-SP-FROM.N64",
            "DMAAlignment-SP/DMAAlignment-SP-TO.N64",
            // The RDP doesn't draw yet.
            "XBUS/RSPXBUSRDP.N64",
        ],
    );
}
