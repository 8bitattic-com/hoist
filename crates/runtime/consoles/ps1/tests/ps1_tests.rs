//! JaCzekanski's ps1-tests and nugget's sound tests, on OpenBIOS, a free BIOS.
//! Fetch them with `scripts/fetch-test-roms.sh` (they are not committed).
//!
//! JaCzekanski's tests that print `pass - <case>` and `fail - <case>` are checked
//! against the log of a real console that comes with each (`psx.log`):
//! every case it passed must pass, except the ones listed as known to fail.
//! A test also fails if a known failure now passes, so the lists stay
//! current.

use hoist_ps1::cpu::{Exe, Ps1};
use hoist_ps1::machine::Machine;

/// The BIOS and the test program `rel` (`cpu/cop`), with the console's log.
fn load(rel: &str) -> (Vec<u8>, Exe, String) {
    let (bios, exe) = load_exe(rel);
    let log = String::from_utf8(read(&format!("{rel}/psx.log"))).expect("a text file");
    (bios, exe, log)
}

/// The BIOS and the test program `rel`.
fn load_exe(rel: &str) -> (Vec<u8>, Exe) {
    let name = rel.rsplit('/').next().unwrap_or(rel);
    load_file(&format!("{rel}/{name}.exe"))
}

/// The BIOS and the program in `path`.
fn load_file(path: &str) -> (Vec<u8>, Exe) {
    let exe = read(path);
    let exe = Exe::parse(&exe).expect("a PS-X EXE");
    (read("bios/openbios.bin"), exe)
}

fn read(path: &str) -> Vec<u8> {
    hoist_test_roms::read(&format!("ps1/{path}"))
}

/// The cases a log says passed and failed.
fn cases(log: &str) -> (Vec<String>, Vec<String>) {
    let (mut pass, mut fail) = (Vec::new(), Vec::new());
    for line in log.lines() {
        let line = line.trim_start_matches(['%', ' ']);
        if let Some(c) = line.strip_prefix("pass - ") {
            pass.push(c.trim().to_string());
        } else if let Some(c) = line.strip_prefix("fail - ") {
            fail.push(c.trim().to_string());
        }
    }
    (pass, fail)
}

/// Run test `rel` until it has reported every case the console did, or
/// stops, or `frames` pass; check the cases against `known_failures`.
fn pass_fail(rel: &str, frames: u32, known_failures: &[&str]) {
    let (bios, exe, log) = load(rel);
    let (want, _) = cases(&log);
    for k in known_failures {
        assert!(want.iter().any(|w| w == k), "{rel}: {k} is not a case");
    }
    let mut ps1 = Ps1::new(Machine::new(bios, Default::default(), 0));
    ps1.exe = Some(exe);
    ps1.tty = true;
    let mut stopped = None;
    for f in 0..frames {
        if let Err(e) = ps1.run_frame() {
            stopped = Some(format!("frame {f}: {e}"));
            break;
        }
        let (pass, fail) = cases(&String::from_utf8_lossy(&ps1.machine.tty));
        if want.iter().all(|w| pass.contains(w) || fail.contains(w)) {
            break;
        }
    }
    let tty = String::from_utf8_lossy(&ps1.machine.tty).into_owned();
    let (pass, _) = cases(&tty);
    let mut wrong = Vec::new();
    for w in &want {
        let known = known_failures.contains(&w.as_str());
        match (pass.contains(w), known) {
            (false, false) => wrong.push(format!("  fails: {w}")),
            (true, true) => wrong.push(format!("  now passes (not a known failure): {w}")),
            _ => {}
        }
    }
    let stopped = stopped.map_or(String::new(), |s| format!("stopped at {s}\n"));
    assert!(
        wrong.is_empty(),
        "{rel}:\n{}\n{stopped}{tty}",
        wrong.join("\n")
    );
}

#[test]
fn gte_all_commands() {
    // Every GTE command and register against values from a real console.
    let (bios, exe, _) = load("gte/test-all");
    let mut ps1 = Ps1::new(Machine::new(bios, Default::default(), 0));
    ps1.exe = Some(exe);
    ps1.tty = true;
    for _ in 0..600 {
        ps1.run_frame().expect("runs");
        if String::from_utf8_lossy(&ps1.machine.tty).contains("Done.") {
            break;
        }
    }
    let tty = String::from_utf8_lossy(&ps1.machine.tty);
    assert!(tty.contains("Passed tests: 1150"), "{tty}");
    assert!(tty.contains("Failed tests: 0"), "{tty}");
}

#[test]
fn cpu_coprocessors() {
    // The coprocessor-usable bits are not done: a disabled coprocessor
    // raises no exception.
    pass_fail(
        "cpu/cop",
        600,
        &[
            "testSwc0Disabled",
            "testCop1Disabled",
            "testCop2Disabled",
            "testSwc2Disabled",
            "testCop3Disabled",
            "testSwc3Disabled",
            "testDisabledCoprocessorThrowsCoprocessorUnusable",
        ],
    );
}

#[test]
fn cpu_code_in_io() {
    // Code runs only from RAM and the BIOS.
    pass_fail(
        "cpu/code-in-io",
        600,
        &[
            "testCodeInScratchpad",
            "testCodeInMDEC",
            "testCodeInInterrupts",
            "testCodeInSPU",
            "testCodeInDMA0",
            "testCodeInDMAControl",
        ],
    );
}

#[test]
fn dma_priority_and_enable() {
    pass_fail("dma/dpcr", 600, &[]);
}

#[test]
fn dma_ordering_table_clear() {
    pass_fail("dma/otc-test", 600, &[]);
}

#[test]
fn gpu_texpage_register() {
    pass_fail("gpu/gp0-e1", 600, &[]);
}

#[test]
fn gpu_mask_bit() {
    pass_fail("gpu/mask-bit", 600, &[]);
}

#[test]
fn spu_memory_transfer() {
    // DMA is instant.
    pass_fail(
        "spu/memory-transfer",
        600,
        &["testDMAWriteTiming", "testDMAReadTiming"],
    );
}

/// Run drawing test `rel` for `frames`, then compare VRAM with the
/// console's (`vram.png`, 5 bits a channel shown as 8) over `area` (x, y,
/// width, height): every pixel must match.
fn vram(rel: &str, frames: u32, area: (usize, usize, usize, usize)) {
    let (bios, exe) = load_exe(rel);
    let png = read(&format!("{rel}/vram.png"));
    let mut decoder = png::Decoder::new(std::io::Cursor::new(png));
    decoder.set_transformations(png::Transformations::EXPAND);
    let mut reader = decoder.read_info().expect("a PNG");
    let mut want = vec![0; reader.output_buffer_size().expect("a size")];
    let info = reader.next_frame(&mut want).expect("a PNG");
    let channels = info.color_type.samples();
    let mut ps1 = Ps1::new(Machine::new(bios, Default::default(), 0));
    ps1.exe = Some(exe);
    for _ in 0..frames {
        ps1.run_frame().expect("runs");
    }
    let vram = &ps1.machine.gpu.vram;
    let (x0, y0, w, h) = area;
    let mut wrong = 0;
    let mut first = None;
    for y in y0..y0 + h {
        for x in x0..x0 + w {
            let px = &want[(y * info.width as usize + x) * channels..][..3];
            let c = vram[y * 1024 + x];
            let ours = [c & 31, c >> 5 & 31, c >> 10 & 31];
            if px.iter().zip(ours).any(|(&p, o)| (p >> 3) as u16 != o) {
                wrong += 1;
                first.get_or_insert((x, y));
            }
        }
    }
    assert_eq!(
        wrong, 0,
        "{rel}: {wrong} pixels differ, the first at {first:?}"
    );
}

/// The whole of VRAM.
const ALL: (usize, usize, usize, usize) = (0, 0, 1024, 512);

#[test]
fn gpu_draws_as_a_console_does() {
    for rel in [
        "gpu/triangle",
        "gpu/quad",
        "gpu/rectangles",
        "gpu/clipping",
        "gpu/texture-overflow",
        "gpu/uv-interpolation",
        "gpu/vram-to-vram-overlap",
        "gpu/texture-flip",
    ] {
        vram(rel, 120, ALL);
    }
    // The console's VRAM held other things around the picture.
    vram("gpu/transparency", 120, (0, 0, 320, 240));
}

/// Run nugget's sound test `name` until it ends. Returns whether it passes, and
/// what it printed, which names the cases that fail.
fn sound_test(name: &str) -> (bool, String) {
    let (bios, exe) = load_file(&format!("nugget/spu/{name}.exe"));
    let mut ps1 = Ps1::new(Machine::new(bios, Default::default(), 0));
    ps1.exe = Some(exe);
    ps1.tty = true;
    // It ends with a break OpenBIOS doesn't know, its result in a0: the BIOS
    // prints the registers, and halts.
    let result = |tty: &str| {
        let (_, registers) = tty.split_once("=== Unimplemented a0:40")?;
        let (_, a0) = registers.split_once("\na0 = 0x")?;
        u32::from_str_radix(a0.get(..8)?, 16).ok()
    };
    for _ in 0..7200 {
        let ran = ps1.run_frame();
        ps1.machine.spu.take_samples();
        let tty = String::from_utf8_lossy(&ps1.machine.tty);
        if let Some(a0) = result(&tty) {
            return (a0 == 0, tty.into_owned());
        }
        if let Err(e) = ran {
            return (false, format!("{tty}\nstopped: {e}"));
        }
    }
    (
        false,
        String::from_utf8_lossy(&ps1.machine.tty).into_owned(),
    )
}

/// The sound chip against what nugget's author measured on consoles.
#[test]
fn spu_as_a_console_does() {
    // Registers count for every voice at once, where on a console each voice
    // reads them in its turn within a sample; and transfers are instant.
    const KNOWN_FAILURES: [&str; 4] = ["pitch-write", "reverb-turns", "transfer", "voice-turns"];
    // The longest first, so that none is left to run alone.
    let tests = [
        "sweep-steps",
        "voice-turns",
        "volsweep",
        "irqrefire",
        "revirq",
        "upload-tail",
        "keyon-decode",
        "reverb-core",
        "adpcm-decode",
        "capring",
        "endmute",
        "endredirect",
        "endx",
        "envx-write",
        "flag07",
        "irq-position",
        "key-timing",
        "konlatch",
        "mid-block",
        "mute",
        "offvoice",
        "pitch-mod",
        "pitch-write",
        "read-ahead",
        "register-width",
        "reverb-address",
        "reverb-send",
        "reverb-turns",
        "silent-pitch",
        "spu-off",
        "transfer",
        "upload-exact",
    ];
    let next = std::sync::atomic::AtomicUsize::new(0);
    let wrong = std::sync::Mutex::new(Vec::new());
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| {
                while let Some(&name) =
                    tests.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
                {
                    let (passed, tty) = sound_test(name);
                    let known = KNOWN_FAILURES.contains(&name);
                    let what = match (passed, known) {
                        (false, false) => format!("{name} fails:\n{tty}"),
                        (true, true) => format!("{name} now passes (not a known failure)"),
                        _ => continue,
                    };
                    wrong.lock().expect("no test panics").push(what);
                }
            });
        }
    });
    let wrong = wrong.into_inner().expect("no test panics");
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
