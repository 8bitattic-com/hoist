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
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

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

/// Frames in a row that must match for a test to be done. Tests repeat,
/// and some are only right the first time round.
const SETTLED: u32 = 10;

/// Run `rom` until its green and red have matched `png`'s for [`SETTLED`]
/// frames, or for `frames` frames: `Ok` when the last one matches, else its
/// counts and `png`'s.
fn check(rom: &Path, png: &Path, frames: u32) -> Result<(), String> {
    let bytes = std::fs::read(rom).map_err(|e| e.to_string())?;
    let rom: &'static [u8] = normalize(&bytes).ok_or("not an N64 image")?.leak();
    let mut n64 = N64::new(Machine::new(rom)?);
    let (want, w, h) = read_png(png);
    let mut result = Err("no frames".into());
    let mut matched = 0;
    for f in 0..frames {
        n64.run_frame().map_err(|e| format!("frame {f}: {e}"))?;
        let vi = &n64.machine.vi;
        // Until it is seen to match, below.
        let before = std::mem::take(&mut matched);
        if vi.width != w {
            result = Err(format!(
                "{}x{} frame, {w}x{h} screenshot",
                vi.width, vi.height
            ));
            continue;
        }
        // A line-doubled screenshot has twice the lines.
        let scale = ((h as f64 / vi.height as f64).round() as usize).max(1);
        let (g, r) = colours(vi.pixels.as_chunks::<4>().0.iter().map(|p| &p[..]));
        // Screenshots can show a few more lines than the video range does: count only ours.
        let lines = (vi.height as usize * scale).min(h as usize);
        let (wg, wr) = colours(want[..lines * w as usize].iter().map(|p| &p[..]));
        if (g * scale, r * scale) != (wg, wr) {
            result = Err(format!(
                "green {g} and red {r} (x{scale}); the screenshot has {wg} and {wr}"
            ));
            continue;
        }
        result = Ok(());
        matched = before + 1;
        // A screenshot without results says nothing about when the test is
        // done, so that one runs to the end.
        if matched == SETTLED && wg + wr > 0 {
            break;
        }
    }
    result
}

/// Run `rom` for `frames` frames, and compare its picture with `png`'s:
/// `Ok` when under 1% of pixels are more than 32 off in any channel, else
/// the share that is.
fn check_picture(rom: &Path, png: &Path, frames: u32) -> Result<(), String> {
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
    // Some screenshots show our lines as they are, others stretched (or
    // doubled) to their height: compare both ways and keep the closer.
    let lines = (vi.height as usize).min(h as usize);
    let count = |row: &dyn Fn(usize) -> usize| {
        let mut bad = 0;
        for y in 0..vi.height as usize {
            for x in 0..w as usize {
                let got = &vi.pixels[(y * w as usize + x) * 4..][..3];
                let exp = want[row(y).min(h as usize - 1) * w as usize + x];
                if (0..3).any(|i| got[i].abs_diff(exp[i]) > 32) {
                    bad += 1;
                }
            }
        }
        bad
    };
    let stretched = |y: usize| ((y as f64 + 0.5) * h as f64 / vi.height as f64) as usize;
    let bad = count(&stretched).min(if lines == vi.height as usize {
        count(&|y| y)
    } else {
        usize::MAX
    });
    let lines = vi.height as usize;
    let share = bad as f64 / (lines * w as usize) as f64;
    if share < 0.01 {
        Ok(())
    } else {
        Err(format!("{:.1}% of pixels differ", share * 100.0))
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
    suite_with(sub, frames, known, check);
}

/// [`suite`] for tests that draw a picture rather than results.
fn picture_suite(sub: &str, frames: u32, known: &[&str]) {
    suite_with(sub, frames, known, check_picture);
}

fn suite_with(
    sub: &str,
    frames: u32,
    known: &[&str],
    check: fn(&Path, &Path, u32) -> Result<(), String>,
) {
    // Parallel work on several threads: what is drawn mustn't change.
    hoist_core::jobs::set_threads(4);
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
    // The tests don't depend on each other: run one on each core.
    let next = AtomicUsize::new(0);
    let wrong = Mutex::new(Vec::new());
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get());
    std::thread::scope(|s| {
        for _ in 0..threads.min(all.len()) {
            s.spawn(|| {
                while let Some((name, rom, png)) = all.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let result = check(rom, png, frames);
                    eprintln!("{sub}/{name}: {result:?}");
                    if result.is_ok() == known.contains(&name.as_str()) {
                        wrong.lock().unwrap().push(format!("{name}: {result:?}"));
                    }
                }
            });
        }
    });
    let mut wrong = wrong.into_inner().unwrap();
    wrong.sort();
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
            // Its picture, drawn over the XBUS, differs.
            "XBUS/RSPXBUSRDP.N64",
        ],
    );
}

#[test]
fn rdp() {
    picture_suite(
        "RDP",
        30,
        &[
            // The test moves its picture, so the frame differs.
            "16BPP/Triangle/Cube/FillTriangle320x240/CubeFillTriangle16BPP320X240.N64",
            "16BPP/Triangle/Rotate/FillTriangle/LeftMajorTriangle320x240/RotateLeftMajorTriangle16BPP320X240.N64",
            "16BPP/Triangle/Rotate/FillTriangle/RightMajorTriangle320x240/RotateRightMajorTriangle16BPP320X240.N64",
            "32BPP/Triangle/Cube/FillTriangle320x240/CubeFillTriangle32BPP320X240.N64",
            "32BPP/Triangle/Rotate/FillTriangle/LeftMajorTriangle320x240/RotateLeftMajorTriangle32BPP320X240.N64",
            "32BPP/Triangle/Rotate/FillTriangle/RightMajorTriangle320x240/RotateRightMajorTriangle32BPP320X240.N64",
            // YUV textures aren't converted.
            "16BPP/Rectangle/TextureRectangle/Cycle1TextureRectangleYUV16B320x240/Cycle1TextureRectangle16BPPYUV16B320X240.N64",
            "16BPP/Triangle/TextureTriangle/Cycle1TextureTriangleYUV16B320x240/Cycle1TextureTriangle16BPPYUV16B320X240.N64",
            "32BPP/Rectangle/TextureRectangle/Cycle1TextureRectangleYUV16B320x240/Cycle1TextureRectangle32BPPYUV16B320X240.N64",
            "32BPP/Triangle/TextureTriangle/Cycle1TextureTriangleYUV16B320x240/Cycle1TextureTriangle32BPPYUV16B320X240.N64",
            // Coverage isn't blended into the picture and there is no dither,
            // and the combiner rounds differently: edges and gradients differ
            // a little.
            "16BPP/Triangle/FillZBufferTriangle320x240/Cycle1FillZBufferTriangle16BPP320X240.N64",
            "32BPP/Triangle/FillZBufferTriangle320x240/Cycle1FillZBufferTriangle32BPP320X240.N64",
            "AlphaCompare/AlphaCompare.N64",
            "AlphaCoverage/AlphaCoverage.N64",
            "CombinerLongTailConstants/CombinerLongTailConstants.N64",
            "CombinerOverflow/CombinerOverflow.N64",
            "RDPModeInput/RDPModeInput.N64",
            "RDPTex0And1/RDPTex0And1.N64",
            // Texture rectangles are still sampled at pixel centres, and
            // 4-bit and intensity texels and palettes filter a little apart.
            "16BPP/Rectangle/TextureRectangle/Cycle1TextureRectangleI4B320x240/Cycle1TextureRectangle16BPPI4B320X240.N64",
            "16BPP/Rectangle/TextureRectangle/Cycle1TextureRectangleI8B320x240/Cycle1TextureRectangle16BPPI8B320X240.N64",
            "16BPP/Rectangle/TextureRectangle/Cycle1TextureRectangleIA4B320x240/Cycle1TextureRectangle16BPPIA4B320X240.N64",
            "16BPP/Rectangle/TextureRectangle/TLUT/Cycle1TextureRectangleTLUTIA4B320x240/Cycle1TextureRectangle16BPPTLUTIA4B320X240.N64",
            "16BPP/Rectangle/TextureRectangle/TLUT/Cycle1TextureRectangleTLUTRGBA4B320x240/Cycle1TextureRectangle16BPPTLUTRGBA4B320X240.N64",
            "16BPP/Triangle/TextureTriangle/Cycle1TextureTriangleI4B320x240/Cycle1TextureTriangle16BPPI4B320X240.N64",
            "16BPP/Triangle/TextureTriangle/Cycle1TextureTriangleI8B320x240/Cycle1TextureTriangle16BPPI8B320X240.N64",
            "16BPP/Triangle/TextureTriangle/Cycle1TextureTriangleIA4B320x240/Cycle1TextureTriangle16BPPIA4B320X240.N64",
            "16BPP/Triangle/TextureTriangle/TLUT/CopyTextureTriangleTLUTRGBA4B320x240/CopyTextureTriangle16BPPTLUTRGBA4B320X240.N64",
            "16BPP/Triangle/TextureTriangle/TLUT/Cycle1TextureTriangleTLUTIA4B320x240/Cycle1TextureTriangle16BPPTLUTIA4B320X240.N64",
            "16BPP/Triangle/TextureTriangle/TLUT/Cycle1TextureTriangleTLUTRGBA4B320x240/Cycle1TextureTriangle16BPPTLUTRGBA4B320X240.N64",
            "32BPP/Rectangle/TextureRectangle/Cycle1TextureRectangleI4B320x240/Cycle1TextureRectangle32BPPI4B320X240.N64",
            "32BPP/Rectangle/TextureRectangle/Cycle1TextureRectangleIA4B320x240/Cycle1TextureRectangle32BPPIA4B320X240.N64",
            "32BPP/Rectangle/TextureRectangle/TLUT/Cycle1TextureRectangleTLUTIA4B320x240/Cycle1TextureRectangle32BPPTLUTIA4B320X240.N64",
            "32BPP/Rectangle/TextureRectangle/TLUT/Cycle1TextureRectangleTLUTRGBA4B320x240/Cycle1TextureRectangle32BPPTLUTRGBA4B320X240.N64",
            "32BPP/Triangle/TextureTriangle/Cycle1TextureTriangleI4B320x240/Cycle1TextureTriangle32BPPI4B320X240.N64",
            "32BPP/Triangle/TextureTriangle/Cycle1TextureTriangleIA4B320x240/Cycle1TextureTriangle32BPPIA4B320X240.N64",
            "32BPP/Triangle/TextureTriangle/TLUT/Cycle1TextureTriangleTLUTIA4B320x240/Cycle1TextureTriangle32BPPTLUTIA4B320X240.N64",
            "32BPP/Triangle/TextureTriangle/TLUT/Cycle1TextureTriangleTLUTRGBA4B320x240/Cycle1TextureTriangle32BPPTLUTRGBA4B320X240.N64",
            "8BPP/Rectangle/TextureRectangle/TLUT/InternalPalette/InternalPalette.N64",
            "TEXRECT_Palette/TEXRECT_Palette.N64",
            "TextureCoordinates1/TextureCoordinates1.N64",
            // Palettes loaded from unusual image sizes, clamping in some mask and
            // shift cases, and 8-bit framebuffers.
            "LoadTLUT/LoadTLUT_b16_b16.N64",
            "LoadTLUT/LoadTLUT_b16_b32.N64",
            "LoadTLUT/LoadTLUT_b16_b8.N64",
            "LoadTLUT/LoadTLUT_b16_b8_uls16.N64",
            "LoadTLUT/LoadTLUT_b16_overflow.N64",
            "LoadTLUT/LoadTLUT_b32_b16.N64",
            "LoadTLUT/LoadTLUT_b32_b32.N64",
            "LoadTLUT/LoadTLUT_b32_b4.N64",
            "LoadTLUT/LoadTLUT_b32_b8.N64",
            "LoadTLUT/LoadTLUT_b8_b16.N64",
            "LoadTLUT/LoadTLUT_b8_b32.N64",
            "LoadTLUT/LoadTLUT_b8_b4.N64",
            "LoadTLUT/LoadTLUT_b8_b8.N64",
            "TexturesMaskShiftMirror/TexturesMaskCMShiftT0_3.N64",
            "TexturesMaskShiftMirror/TexturesMaskCMShiftT0_4.N64",
            "TexturesMaskShiftMirror/TexturesMaskCMShiftT15_3.N64",
            "TexturesMaskShiftMirror/TexturesMaskCMShiftT15_4.N64",
            "TexturesMaskShiftMirror/TexturesMaskCMShiftT1_3.N64",
            "TexturesMaskShiftMirror/TexturesMaskCMShiftT1_4.N64",
        ],
    );
}

#[test]
fn rdp_test() {
    suite("RDPTest", 60, &[]);
}
