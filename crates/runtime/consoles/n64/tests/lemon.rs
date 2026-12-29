//! PeterLemon's N64 tests. Fetch them with `scripts/fetch-test-roms.sh` (they
//! are not committed).
//!
//! Each test draws its cases' results, PASS in green and FAIL in red, and
//! comes with a screenshot of them. Some screenshots come from slightly
//! different builds of their test, with rows a few pixels apart, and some
//! show the picture line-doubled or a few lines more than the video range
//! covers. So a test's frame must show as much green and red as the same
//! lines of its screenshot (scaled to its height), except for the
//! tests listed as known to differ. Those must differ by just as much
//! as the list says: more is a new fault, and less is for the list to record.

use hoist_n64::N64;
use hoist_n64::cart::normalize;
use hoist_n64::machine::Machine;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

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

/// The tests that come without one, so aren't run here.
const NO_SCREENSHOT: [&str; 3] = ["COP0Register.N64", "CP1TIMINGNTSC.N64", "CPUTIMINGNTSC.N64"];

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

/// The tests that move their picture, and for how many frames to look for the
/// moment their screenshot shows.
const MOVING: [(&str, u32); 6] = [
    ("CubeFillTriangle16BPP320X240.N64", 30),
    ("CubeFillTriangle32BPP320X240.N64", 30),
    ("RotateLeftMajorTriangle16BPP320X240.N64", 120),
    ("RotateLeftMajorTriangle32BPP320X240.N64", 120),
    ("RotateRightMajorTriangle16BPP320X240.N64", 120),
    ("RotateRightMajorTriangle32BPP320X240.N64", 120),
];

/// Run `rom` for `frames` frames, and compare its picture with `png`'s:
/// `Ok` when under 1% of pixels differ, else how many do. A test in
/// [`MOVING`] is compared after every frame, and the closest counts.
fn check_picture(rom: &Path, png: &Path, frames: u32) -> Result<(), String> {
    let moving = MOVING.iter().find(|(name, _)| rom.ends_with(name));
    let frames = moving.map_or(frames, |m| m.1);
    let bytes = std::fs::read(rom).map_err(|e| e.to_string())?;
    let rom: &'static [u8] = normalize(&bytes).ok_or("not an N64 image")?.leak();
    let mut n64 = N64::new(Machine::new(rom)?);
    let want = read_png(png);
    let mut closest: Option<(usize, f64)> = None;
    for f in 0..frames {
        n64.run_frame().map_err(|e| format!("frame {f}: {e}"))?;
        let last = f + 1 == frames;
        if moving.is_none() && !last {
            continue;
        }
        let vi = &n64.machine.vi;
        // Nothing is shown yet in a moving test's first frames.
        let Some(differ) = pixels_differing(&vi.pixels, vi.width, vi.height, &want) else {
            if last && closest.is_none() {
                let (_, w, h) = want;
                return Err(format!(
                    "{}x{} frame, {w}x{h} screenshot",
                    vi.width, vi.height
                ));
            }
            continue;
        };
        let share = differ as f64 / (vi.width * vi.height) as f64;
        if closest.is_none_or(|c| share < c.1) {
            closest = Some((differ, share));
        }
        if share < 0.01 {
            return Ok(());
        }
    }
    let (differ, share) = closest.ok_or("no frames")?;
    Err(format!("{differ} pixels differ, {:.1}%", share * 100.0))
}

/// How many pixels of a frame are more than 32 off a screenshot's in any
/// channel; `None` if their widths don't go together.
fn pixels_differing(
    pixels: &[u8],
    width: u32,
    height: u32,
    (want, w, h): &(Vec<[u8; 3]>, u32, u32),
) -> Option<usize> {
    if width == 0 || height == 0 || w % width != 0 {
        return None;
    }
    let (width, height, w, h) = (width as usize, height as usize, *w as usize, *h as usize);
    // A narrow frame's screenshot has each pixel more than once.
    let across = w / width;
    let count = |row: &dyn Fn(usize) -> usize| {
        let mut bad = 0;
        for y in 0..height {
            for x in 0..width {
                let got = &pixels[(y * width + x) * 4..][..3];
                let exp = want[row(y).min(h - 1) * w + x * across];
                if (0..3).any(|i| got[i].abs_diff(exp[i]) > 32) {
                    bad += 1;
                }
            }
        }
        bad
    };
    // Some screenshots show our lines as they are, others stretched (or
    // doubled) to their height: compare both ways and keep the closer.
    let stretched = count(&|y| ((y as f64 + 0.5) * h as f64 / height as f64) as usize);
    if height > h {
        return Some(stretched);
    }
    Some(stretched.min(count(&|y| y)))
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
    let root = hoist_test_roms::folder(&format!("n64/{sub}"));
    let mut roms = Vec::new();
    walk(&root, &mut roms);
    roms.sort();
    roms.into_iter()
        .filter_map(|rom| {
            let png = rom.with_extension("png");
            let name = rom.strip_prefix(&root).ok()?.display().to_string();
            if NO_SCREENSHOT.iter().any(|n| rom.ends_with(n)) {
                return None;
            }
            assert!(png.exists(), "{sub}/{name} has no screenshot");
            Some((name, rom, png))
        })
        .collect()
}

/// A test known to differ from its screenshot, and what it reports. That must
/// not change, so that a new fault shows in it too; a change that moves it
/// closer records the new one.
type Known<'a> = &'a [(&'a str, &'a str)];

/// Run every test under `sub` for `frames` frames; those in `known` must
/// differ from their screenshots as they are said to, and the rest must match.
fn suite(sub: &str, frames: u32, known: Known) {
    suite_with(sub, frames, known, check);
}

/// [`suite`] for tests that draw a picture rather than results.
fn picture_suite(sub: &str, frames: u32, known: Known) {
    suite_with(sub, frames, known, check_picture);
}

fn suite_with(
    sub: &str,
    frames: u32,
    known: Known,
    check: fn(&Path, &Path, u32) -> Result<(), String>,
) {
    // Parallel work on several threads: what is drawn mustn't change.
    hoist_core::jobs::set_threads(4);
    let all = tests(sub);
    assert!(!all.is_empty(), "{sub}: no tests");
    for (k, _) in known {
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
                    let known = known.iter().find(|k| k.0 == name).map(|k| k.1);
                    let problem = match (&result, known) {
                        (Ok(()), None) => continue,
                        (Err(now), Some(known)) if now == known => continue,
                        (Ok(()), Some(known)) => format!("matches now, known as: {known}"),
                        (Err(now), Some(known)) => format!("{now}; known as: {known}"),
                        (Err(now), None) => now.clone(),
                    };
                    wrong.lock().unwrap().push(format!("{name}: {problem}"));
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
            (
                "Syscall/ExceptionSyscallDelay.n64",
                "frame 1: illegal instruction 0x10000003 at 0x80001218",
            ),
            (
                "Syscall/ExceptionSyscallDelay2.n64",
                "frame 1: illegal instruction 0x14000003 at 0x80001218",
            ),
            (
                "Trap/ExceptionTEQDelay.n64",
                "frame 1: illegal instruction 0x10000003 at 0x80001218",
            ),
            // TLB misses and unaligned accesses raise no exception.
            (
                "TLB/ExceptionTLBReadMiss.n64",
                "green 0 and red 1197 (x1); the screenshot has 0 and 0",
            ),
            (
                "TLB/ExceptionTLBReadMissDelay.n64",
                "green 0 and red 1197 (x1); the screenshot has 0 and 0",
            ),
            (
                "TLB/ExceptionTLBReadMissNested.n64",
                "green 0 and red 1197 (x1); the screenshot has 0 and 0",
            ),
            (
                "TLB/ExceptionTLBReadMissNestedDelay.n64",
                "green 0 and red 1197 (x1); the screenshot has 0 and 0",
            ),
            (
                "TLB/ExceptionTLBWriteMiss.n64",
                "green 0 and red 1197 (x1); the screenshot has 0 and 0",
            ),
            (
                "TLB/ExceptionTLBWriteMissDelay.n64",
                "green 0 and red 1197 (x1); the screenshot has 0 and 0",
            ),
            (
                "Unaligned/ExceptionUnaligned.n64",
                "green 0 and red 1026 (x1); the screenshot has 0 and 0",
            ),
            (
                "Unaligned/ExceptionUnalignedDelay.n64",
                "green 0 and red 1026 (x1); the screenshot has 0 and 0",
            ),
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
            (
                "CP2/LOADSTORE/LWV/RSPCP2LWV.N64",
                "green 0 and red 3537 (x1); the screenshot has 0 and 2340",
            ),
            (
                "CP2/RESERVED/V073/RSPCP2V073.N64",
                "green 0 and red 2652 (x1); the screenshot has 0 and 1968",
            ),
            (
                "CP2/RESERVED/VACC/RSPCP2VACC.N64",
                "green 0 and red 3284 (x1); the screenshot has 0 and 1916",
            ),
            (
                "CP2/RESERVED/VEXTN/RSPCP2VEXTN.N64",
                "green 0 and red 2677 (x1); the screenshot has 0 and 1993",
            ),
            (
                "CP2/RESERVED/VEXTQ/RSPCP2VEXTQ.N64",
                "green 0 and red 2679 (x1); the screenshot has 0 and 1995",
            ),
            (
                "CP2/RESERVED/VEXTT/RSPCP2VEXTT.N64",
                "green 0 and red 2699 (x1); the screenshot has 0 and 2015",
            ),
            (
                "CP2/RESERVED/VMULQ/RSPCP2VMULQ.N64",
                "green 0 and red 2853 (x1); the screenshot has 0 and 1998",
            ),
            (
                "CP2/RESERVED/VSAC/RSPCP2VSAC.N64",
                "green 0 and red 2600 (x1); the screenshot has 0 and 1916",
            ),
            // Its picture, drawn over the XBUS, differs.
            (
                "XBUS/RSPXBUSRDP.N64",
                "green 0 and red 26880 (x1); the screenshot has 0 and 27120",
            ),
        ],
    );
}

#[test]
fn rdp() {
    picture_suite(
        "RDP",
        30,
        &[
            // These move, and the closest of their frames is a little apart.
            (
                "16BPP/Triangle/Cube/FillTriangle320x240/CubeFillTriangle16BPP320X240.N64",
                "1180 pixels differ, 1.6%",
            ),
            (
                "16BPP/Triangle/Rotate/FillTriangle/LeftMajorTriangle320x240/RotateLeftMajorTriangle16BPP320X240.N64",
                "917 pixels differ, 1.2%",
            ),
            (
                "16BPP/Triangle/Rotate/FillTriangle/RightMajorTriangle320x240/RotateRightMajorTriangle16BPP320X240.N64",
                "924 pixels differ, 1.2%",
            ),
            (
                "32BPP/Triangle/Cube/FillTriangle320x240/CubeFillTriangle32BPP320X240.N64",
                "1181 pixels differ, 1.6%",
            ),
            (
                "32BPP/Triangle/Rotate/FillTriangle/LeftMajorTriangle320x240/RotateLeftMajorTriangle32BPP320X240.N64",
                "917 pixels differ, 1.2%",
            ),
            // YUV textures aren't converted.
            (
                "16BPP/Rectangle/TextureRectangle/Cycle1TextureRectangleYUV16B320x240/Cycle1TextureRectangle16BPPYUV16B320X240.N64",
                "8064 pixels differ, 10.6%",
            ),
            (
                "16BPP/Triangle/TextureTriangle/Cycle1TextureTriangleYUV16B320x240/Cycle1TextureTriangle16BPPYUV16B320X240.N64",
                "8064 pixels differ, 10.6%",
            ),
            (
                "32BPP/Rectangle/TextureRectangle/Cycle1TextureRectangleYUV16B320x240/Cycle1TextureRectangle32BPPYUV16B320X240.N64",
                "8064 pixels differ, 10.6%",
            ),
            (
                "32BPP/Triangle/TextureTriangle/Cycle1TextureTriangleYUV16B320x240/Cycle1TextureTriangle32BPPYUV16B320X240.N64",
                "8064 pixels differ, 10.6%",
            ),
            // Coverage isn't blended into the picture and there is no dither:
            // edges and gradients differ a little. The combiner reads the
            // chroma key's constants as nothing.
            (
                "16BPP/Triangle/FillZBufferTriangle320x240/Cycle1FillZBufferTriangle16BPP320X240.N64",
                "825 pixels differ, 1.1%",
            ),
            (
                "32BPP/Triangle/FillZBufferTriangle320x240/Cycle1FillZBufferTriangle32BPP320X240.N64",
                "825 pixels differ, 1.1%",
            ),
            ("AlphaCompare/AlphaCompare.N64", "944 pixels differ, 1.2%"),
            (
                "AlphaCoverage/AlphaCoverage.N64",
                "4810 pixels differ, 1.6%",
            ),
            (
                "CombinerLongTailConstants/CombinerLongTailConstants.N64",
                "29256 pixels differ, 9.6%",
            ),
            (
                "RDPModeInput/RDPModeInput.N64",
                "33230 pixels differ, 43.8%",
            ),
            ("RDPTex0And1/RDPTex0And1.N64", "3584 pixels differ, 1.2%"),
            // Texture rectangles are still sampled at pixel centres, and
            // 4-bit and intensity texels and palettes filter a little apart.
            (
                "16BPP/Rectangle/TextureRectangle/Cycle1TextureRectangleI4B320x240/Cycle1TextureRectangle16BPPI4B320X240.N64",
                "1489 pixels differ, 2.0%",
            ),
            (
                "16BPP/Rectangle/TextureRectangle/Cycle1TextureRectangleI8B320x240/Cycle1TextureRectangle16BPPI8B320X240.N64",
                "1035 pixels differ, 1.4%",
            ),
            (
                "16BPP/Rectangle/TextureRectangle/Cycle1TextureRectangleIA4B320x240/Cycle1TextureRectangle16BPPIA4B320X240.N64",
                "1187 pixels differ, 1.6%",
            ),
            (
                "16BPP/Rectangle/TextureRectangle/TLUT/Cycle1TextureRectangleTLUTIA4B320x240/Cycle1TextureRectangle16BPPTLUTIA4B320X240.N64",
                "4170 pixels differ, 5.5%",
            ),
            (
                "16BPP/Rectangle/TextureRectangle/TLUT/Cycle1TextureRectangleTLUTRGBA4B320x240/Cycle1TextureRectangle16BPPTLUTRGBA4B320X240.N64",
                "784 pixels differ, 1.0%",
            ),
            (
                "16BPP/Triangle/TextureTriangle/Cycle1TextureTriangleI4B320x240/Cycle1TextureTriangle16BPPI4B320X240.N64",
                "1489 pixels differ, 2.0%",
            ),
            (
                "16BPP/Triangle/TextureTriangle/Cycle1TextureTriangleI8B320x240/Cycle1TextureTriangle16BPPI8B320X240.N64",
                "1035 pixels differ, 1.4%",
            ),
            (
                "16BPP/Triangle/TextureTriangle/Cycle1TextureTriangleIA4B320x240/Cycle1TextureTriangle16BPPIA4B320X240.N64",
                "1187 pixels differ, 1.6%",
            ),
            (
                "16BPP/Triangle/TextureTriangle/TLUT/CopyTextureTriangleTLUTRGBA4B320x240/CopyTextureTriangle16BPPTLUTRGBA4B320X240.N64",
                "2295 pixels differ, 3.0%",
            ),
            (
                "16BPP/Triangle/TextureTriangle/TLUT/Cycle1TextureTriangleTLUTIA4B320x240/Cycle1TextureTriangle16BPPTLUTIA4B320X240.N64",
                "4170 pixels differ, 5.5%",
            ),
            (
                "16BPP/Triangle/TextureTriangle/TLUT/Cycle1TextureTriangleTLUTRGBA4B320x240/Cycle1TextureTriangle16BPPTLUTRGBA4B320X240.N64",
                "784 pixels differ, 1.0%",
            ),
            (
                "32BPP/Rectangle/TextureRectangle/Cycle1TextureRectangleI4B320x240/Cycle1TextureRectangle32BPPI4B320X240.N64",
                "772 pixels differ, 1.0%",
            ),
            (
                "32BPP/Rectangle/TextureRectangle/Cycle1TextureRectangleIA4B320x240/Cycle1TextureRectangle32BPPIA4B320X240.N64",
                "1175 pixels differ, 1.5%",
            ),
            (
                "32BPP/Rectangle/TextureRectangle/TLUT/Cycle1TextureRectangleTLUTIA4B320x240/Cycle1TextureRectangle32BPPTLUTIA4B320X240.N64",
                "4163 pixels differ, 5.5%",
            ),
            (
                "32BPP/Rectangle/TextureRectangle/TLUT/Cycle1TextureRectangleTLUTRGBA4B320x240/Cycle1TextureRectangle32BPPTLUTRGBA4B320X240.N64",
                "772 pixels differ, 1.0%",
            ),
            (
                "32BPP/Triangle/TextureTriangle/Cycle1TextureTriangleI4B320x240/Cycle1TextureTriangle32BPPI4B320X240.N64",
                "772 pixels differ, 1.0%",
            ),
            (
                "32BPP/Triangle/TextureTriangle/Cycle1TextureTriangleIA4B320x240/Cycle1TextureTriangle32BPPIA4B320X240.N64",
                "1175 pixels differ, 1.5%",
            ),
            (
                "32BPP/Triangle/TextureTriangle/TLUT/Cycle1TextureTriangleTLUTIA4B320x240/Cycle1TextureTriangle32BPPTLUTIA4B320X240.N64",
                "4163 pixels differ, 5.5%",
            ),
            (
                "32BPP/Triangle/TextureTriangle/TLUT/Cycle1TextureTriangleTLUTRGBA4B320x240/Cycle1TextureTriangle32BPPTLUTRGBA4B320X240.N64",
                "772 pixels differ, 1.0%",
            ),
            // The screenshot is stretched, so its blocks' edges are elsewhere.
            // Their colours match, but for the first: it is 0, which a console
            // left out, comparing it with a blend colour the test never sets.
            (
                "8BPP/Rectangle/TextureRectangle/TLUT/InternalPalette/InternalPalette.N64",
                "8143 pixels differ, 21.5%",
            ),
            (
                "TEXRECT_Palette/TEXRECT_Palette.N64",
                "1536 pixels differ, 2.0%",
            ),
            (
                "TextureCoordinates1/TextureCoordinates1.N64",
                "672 pixels differ, 3.6%",
            ),
        ],
    );
}

#[test]
fn rdp_test() {
    suite("RDPTest", 60, &[]);
}
