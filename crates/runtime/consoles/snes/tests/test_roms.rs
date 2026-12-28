//! Third-party Super NES test ROMs. Fetch them with
//! `scripts/fetch-test-roms.sh` (they are not committed).

use hoist_snes::Snes;

fn load(rel: &str) -> Snes {
    let rom = hoist_test_roms::read(&format!("snes/{rel}"));
    Snes::new(&rom).expect("cartridge")
}

/// The text a test drew: its tilemap's tile numbers are character codes.
fn on_screen(snes: &Snes, word: &str) -> bool {
    let tiles: Vec<u8> = snes.machine.ppu.vram().iter().map(|&w| w as u8).collect();
    tiles.windows(word.len()).any(|w| w == word.as_bytes())
}

/// gilyon's tests run every case, then print `Success`, or stop at the
/// first that fails and print `Failed` with its number.
fn gilyon(rel: &str, frames: u32) {
    let mut snes = load(rel);
    for _ in 0..frames {
        snes.run_frame().unwrap();
        if on_screen(&snes, "Success") {
            return;
        }
        assert!(!on_screen(&snes, "Failed"), "{rel}: a test failed");
    }
    panic!("{rel}: no result");
}

#[test]
fn cpu_instructions() {
    // Every 65816 instruction and addressing mode, with the wrapping rules
    // of native and emulation mode.
    gilyon("cputest-full.sfc", 1200);
}

#[test]
fn spc700_instructions() {
    // Every SPC700 instruction, loaded through the sound unit's boot protocol.
    gilyon("spctest.sfc", 1200);
}
