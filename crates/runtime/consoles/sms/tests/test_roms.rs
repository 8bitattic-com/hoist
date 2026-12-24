//! Runs third-party test ROMs, which check the video chip and its timing from
//! inside. Fetch them with `scripts/fetch-test-roms.sh sms` (they are not
//! committed). Tests are skipped, with a note, when the ROMs are missing.

use hoist_sms::cart::Cartridge;
use hoist_sms::cpu::Cpu;
use hoist_sms::header::{Header, Standard};
use hoist_sms::machine::{Console, Machine};
use std::path::PathBuf;

const DOWN: u8 = 0x02;
const BUTTON_1: u8 = 0x10;

fn boot(name: &str, standard: Standard) -> Option<Console> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../../test-roms/sms")
        .join(name);
    let Ok(rom) = std::fs::read(path) else {
        eprintln!("skipping: {name} not found (run scripts/fetch-test-roms.sh sms)");
        return None;
    };
    let mut header = Header::parse(&rom).unwrap();
    header.standard = standard;
    Some(Console {
        cpu: Cpu::after_bios(),
        machine: Machine::new(Cartridge::new(&rom, &header), &header),
        header,
    })
}

fn run(console: &mut Console, frames: u32) {
    for _ in 0..frames {
        console.run_frame().unwrap();
    }
}

fn press(console: &mut Console, buttons: u8) {
    console.set_buttons(0, buttons);
    run(console, 5);
    console.set_buttons(0, 0);
    run(console, 5);
}

/// FluBBa's VDP test: what the ports do, when interrupts come and flags are
/// set within a line, and sprites. It was checked on a Master System and
/// expects that console's results.
fn vdp_test(standard: Standard) {
    let Some(mut console) = boot("VDPTEST.sms", standard) else {
        return;
    };
    // The tests, of those given, that don't have a pass (0) in their place.
    let failed = |console: &Console, tests: std::ops::RangeInclusive<u16>| {
        tests
            .filter(|n| console.machine.peek(0xC900 + n - 1) != 0)
            .collect::<Vec<_>>()
    };
    // The next page of results, with every place filled first, so that a test
    // that doesn't run can't pass.
    let next_page = |console: &mut Console| {
        for a in 0xC900..0xC93C {
            console.machine.poke(a, 0xEE);
        }
        press(console, BUTTON_1);
        run(console, 800);
    };
    run(&mut console, 200);
    next_page(&mut console);
    assert_eq!(failed(&console, 1..=19), [], "ports ({standard:?})");
    next_page(&mut console);
    // Test 21 says which standard it found.
    let found = match standard {
        Standard::Pal => 1,
        Standard::Ntsc => 2,
    };
    assert_eq!(console.machine.peek(0xC914), found);
    assert_eq!(failed(&console, 22..=36), [], "timing ({standard:?})");
    next_page(&mut console);
    assert_eq!(failed(&console, 43..=60), [], "sprites ({standard:?})");
    // Then a column that is straight if the scroll is read at the right time.
    press(&mut console, BUTTON_1);
    run(&mut console, 100);
    let (pixels, width, _) = console.machine.vdp.picture();
    let rows: Vec<&[u8]> = pixels.chunks(width * 4).map(|r| &r[..64 * 4]).collect();
    let plain = rows[100].chunks(4).all(|p| p == &rows[100][..4]);
    assert!(!plain, "the column is drawn");
    // Its tile repeats every 8 lines; the text is above.
    let bent = (24..184).find(|&y| rows[y] != rows[y + 8]);
    assert_eq!(bent, None, "the column is straight ({standard:?})");
}

#[test]
fn vdp_test_ntsc() {
    vdp_test(Standard::Ntsc);
}

#[test]
fn vdp_test_pal() {
    vdp_test(Standard::Pal);
}

/// The text in mode 4's tile map, if a space is tile `space`.
fn text(console: &Console, space: u16) -> String {
    let map = &console.machine.vdp.vram[0x3800..0x3F00];
    let tile = |t: &[u8]| (u16::from_le_bytes([t[0], t[1]]) & 0x1FF).wrapping_sub(space);
    let char = |t: &[u8]| char::from_u32(tile(t) as u32 + 32).filter(char::is_ascii_graphic);
    map.chunks(2).map(|t| char(t).unwrap_or(' ')).collect()
}

/// sverx's SMS Test Suite finds out which console it runs on from how the
/// hardware behaves.
#[test]
fn test_suite_knows_the_console() {
    for (standard, tv) in [(Standard::Ntsc, "60Hz"), (Standard::Pal, "50Hz")] {
        let Some(mut console) = boot("SMSTestSuite.sms", standard) else {
            return;
        };
        run(&mut console, 60);
        (0..3).for_each(|_| press(&mut console, DOWN));
        press(&mut console, BUTTON_1);
        run(&mut console, 100);
        // Where its font is in video memory follows from a word it prints.
        let shown = (0..0x1C0)
            .map(|space| text(&console, space))
            .find(|t| t.contains("Hardware"))
            .expect("the system information is shown");
        for expected in ["Master System II", "315-5246", "MediaEnable?:Yes", tv] {
            assert!(shown.contains(expected), "{expected:?} in {shown:?}");
        }
    }
}
