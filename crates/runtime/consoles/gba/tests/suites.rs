//! Third-party test ROMs run on the real machine, from the BIOS on: jsmolka's
//! gba-tests, FuzzARM, and the hardware tests NanoBoyAdvance's author wrote
//! against a console. The BIOS is Cult of GBA's, a free one. Fetch them all
//! with `scripts/fetch-test-roms.sh gba`. Tests are skipped, with a note,
//! without them.
//!
//! What is known to fail is listed; a test also fails when one of those
//! passes, so the lists (and the compatibility page) stay accurate.

use hoist_core::GameCore;
use hoist_gba::Gba;
use hoist_gba::core::GbaCore;
use hoist_gba::pack;
use std::path::PathBuf;

fn rom_dir() -> PathBuf {
    std::env::var_os("HOIST_TEST_ROMS")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../../test-roms"))
        .join("gba")
}

/// The console with a test ROM in, or `None` (and a note) without the ROM.
fn boot(rom: &str) -> Option<Gba> {
    let path = rom_dir().join(rom);
    let Ok(rom) = std::fs::read(&path) else {
        eprintln!(
            "skipping: {} not found (run scripts/fetch-test-roms.sh gba)",
            path.display()
        );
        return None;
    };
    let bios = std::fs::read(rom_dir().join("bios/cult-of-gba.bin"))
        .expect("its BIOS (run scripts/fetch-test-roms.sh gba)");
    Some(hoist_gba::core::boot(pack::write(&bios, &rom).leak()).unwrap())
}

fn run(rom: &str, frames: u32) -> Option<Gba> {
    let mut gba = boot(rom)?;
    for _ in 0..frames {
        gba.run_frame();
    }
    Some(gba)
}

/// Frames the BIOS takes to start a game, with some to spare for a test.
const BOOT: u32 = 320;

fn hash(frame: &[u8]) -> u64 {
    frame.iter().fold(0xCBF2_9CE4_8422_2325, |h, &b| {
        (h ^ b as u64).wrapping_mul(0x100_0000_01B3)
    })
}

/// The text a test wrote with libgba's console: its map's tiles are the
/// characters.
fn text(gba: &Gba) -> Vec<String> {
    let vram = &gba.machine.ppu.vram;
    let map = (gba.machine.ppu.written(0x08) as usize >> 8 & 31) * 0x800;
    let row = |y: usize| {
        (0..30)
            .map(|x| (vram[map + y * 64 + x * 2] & 0x7F) as char)
            .map(|c| if c.is_ascii_graphic() { c } else { ' ' })
            .collect::<String>()
            .trim_end()
            .to_string()
    };
    (0..32).map(row).filter(|r| !r.is_empty()).collect()
}

/// The lines of a hardware test that report a failure.
fn failures(gba: &Gba) -> Vec<String> {
    text(gba)
        .into_iter()
        .filter(|l| l.contains("FAIL"))
        .collect()
}

#[test]
fn jsmolka() {
    // The number of the test that failed is in r12, and on the screen.
    for (name, failed) in [
        ("arm", 0),
        ("thumb", 0),
        // Looks for what Nintendo's BIOS leaves behind, and passes on it.
        ("bios", 1),
        ("memory", 0),
        ("unsafe", 0),
        ("flash64", 0),
        ("flash128", 0),
        ("none", 0),
        ("sram", 0),
        // Needs an instruction already fetched to run as it was before a
        // write over it.
        ("nes", 1),
    ] {
        let Some(gba) = run(&format!("jsmolka/{name}.gba"), BOOT + 80) else {
            continue;
        };
        assert_eq!(gba.regs.get(hoist_isa_arm7tdmi::gpr(12)), failed, "{name}");
        if failed == 0 {
            // "All tests passed".
            assert_eq!(hash(&gba.machine.ppu.frame), PASSED, "{name}'s screen");
        }
    }
}

/// Its pictures: a line of text, a row of blues and a row of stripes, as their
/// source draws them.
#[test]
fn jsmolka_pictures() {
    for (name, want) in [
        ("hello", 0x62B7_6C0E_0223_A81C),
        ("shades", 0x19E7_C5AF_1FB0_BF25),
        ("stripes", 0x2F1E_64B4_8356_B525),
    ] {
        let Some(gba) = run(&format!("jsmolka/{name}.gba"), BOOT + 80) else {
            continue;
        };
        assert_eq!(hash(&gba.machine.ppu.frame), want, "{name}");
    }
}

const PASSED: u64 = 0xE5AB_36D2_FCA9_6065;

#[test]
fn fuzzarm() {
    for name in ["ARM_Any", "THUMB_Any"] {
        let Some(gba) = run(&format!("fuzzarm/{name}.gba"), 3000) else {
            continue;
        };
        // "End of testing", and no failures before it.
        assert_eq!(
            hash(&gba.machine.ppu.frame),
            0xAD33_3BA0_23CA_71EC,
            "{name}"
        );
    }
}

/// Tests that print what they measured.
#[test]
fn hardware_timing() {
    for (name, known) in [
        ("latch", &[][..]),
        ("start-delay", &[]),
        ("force-nseq-access", &[]),
        ("burst-into-tears", &[]),
        ("start-stop", &[]),
        ("reload", &[]),
        // Times the BIOS's own code, and passes on Nintendo's.
        (
            "haltcnt",
            &[
                "HALTCNT CPUSET: FAIL 4146",
                "POSTFLG: FAIL 0",
                "HALTCNT CPUSET DMA: FAIL 4145",
                "HALTCNT TIME IWRAM: FAIL 92",
                "HALTCNT TIME ROM: FAIL 216",
            ],
        ),
        ("irq-delay", &[]),
        ("vram-mirror", &[]),
        ("cancel-irq-if", &[]),
        ("cancel-irq-ime", &[]),
        ("cancel-irq-ie", &["#3 NOPs --- FAIL"]),
        (
            "128kb-boundary",
            &["DMA DEC 0801FFF0: FAIL 68", "DMA DEC 0803FFF0: FAIL 68"],
        ),
    ] {
        let Some(gba) = run(&format!("hw-test/{name}.gba"), BOOT + 80) else {
            continue;
        };
        assert_eq!(failures(&gba), known, "{name}");
        let passes = text(&gba).iter().filter(|l| l.contains("PASS")).count();
        assert!(passes > 0, "{name} printed nothing: {:?}", text(&gba));
    }
}

/// When the picture's flags, interrupts and DMAs come, picked from a menu.
#[test]
fn hardware_picture_timing() {
    for (item, frames) in [(0, 3200), (1, 400), (2, 1500), (3, 100)] {
        let Some(mut gba) = run("hw-test/status-irq-dma.gba", BOOT + 20) else {
            return;
        };
        let press = |gba: &mut Gba, mask| {
            for mask in [mask, 0] {
                gba.machine.set_buttons(mask);
                for _ in 0..5 {
                    gba.run_frame();
                }
            }
        };
        for _ in 0..item {
            press(&mut gba, 0x80);
        }
        press(&mut gba, 1);
        for _ in 0..frames {
            gba.run_frame();
        }
        assert_eq!(failures(&gba), [""; 0], "item {item}");
        assert!(text(&gba).iter().any(|l| l.contains("PASS")), "item {item}");
    }
}

/// Pictures, against ones compared by hand with the suite's references. Not
/// here: `greenswap`, which changes the register in the middle of lines.
#[test]
fn hardware_pictures() {
    for (name, want) in [
        ("bgpd", 0xA916_9457_B749_F9A5),
        ("bgx", 0xF9C4_9C3E_4878_57B5),
        ("dispcnt-latch", 0xAF2D_FBEE_E54B_FD61),
        ("sprite-hmosaic", 0xCF42_3452_C3F1_E193),
    ] {
        let Some(gba) = run(&format!("hw-test/{name}.gba"), BOOT + 80) else {
            continue;
        };
        assert_eq!(hash(&gba.machine.ppu.frame), want, "{name}");
    }
}

/// What the module shows of the console, and a save that survives a reset.
#[test]
fn saves_survive_a_reset() {
    let Some(gba) = boot("jsmolka/flash128.gba") else {
        return;
    };
    let image = pack::write(&gba.machine.bios[..], gba.machine.cart.rom).leak();
    let mut core = GbaCore::new(image, None).unwrap();
    let info = core.info();
    assert_eq!(info.saves[0].kind, "flash");
    assert_eq!(info.saves[0].size, 0x2_0000);
    for _ in 0..BOOT {
        core.run_frame().unwrap();
    }
    assert!(core.take_save_dirty(0));
    assert!(!core.take_save_dirty(0));
    let saved = core.save_mut(0).unwrap().to_vec();
    assert!(saved.iter().any(|&b| b != 0xFF));
    core.reset();
    assert_eq!(core.save_mut(0).unwrap(), saved);
    assert_eq!(core.cpu_state().pc, 0);
}
