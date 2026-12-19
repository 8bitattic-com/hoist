//! Third-party NES test ROMs, run when present in `test-roms/nes/`.
//! Fetch them with `scripts/fetch-test-roms.sh` (they are not committed).

use hoist_nes::Nes;
use std::path::PathBuf;

fn load(rel: &str) -> Option<Nes> {
    let dir = std::env::var_os("HOIST_TEST_ROMS")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../../test-roms"));
    let path = dir.join("nes").join(rel);
    let Ok(rom) = std::fs::read(&path) else {
        eprintln!(
            "skipping: {} not found (run scripts/fetch-test-roms.sh)",
            path.display()
        );
        return None;
    };
    Some(Nes::new(&rom).expect("cartridge"))
}

/// blargg's newer tests report through $6000 (status) and $6004 (text).
fn blargg(rel: &str) {
    let Some(mut nes) = load(rel) else { return };
    for _ in 0..60 * 60 {
        nes.run_frame().unwrap();
        let ram = &nes.machine.cart.prg_ram;
        if ram[1..4] == [0xDE, 0xB0, 0x61] && ram[0] < 0x80 {
            let text: String = ram[4..]
                .iter()
                .take_while(|&&b| b != 0)
                .map(|&b| b as char)
                .collect();
            assert_eq!(ram[0], 0, "{rel}: {text}");
            return;
        }
    }
    panic!("{rel}: no result");
}

/// Older tests only print their result: look for it in the nametables.
fn on_screen(rel: &str, frames: u32, word: &[u8]) {
    let Some(mut nes) = load(rel) else { return };
    for _ in 0..frames {
        nes.run_frame().unwrap();
    }
    let vram = nes.machine.ppu.vram();
    assert!(
        vram.windows(word.len()).any(|w| w == word),
        "{rel}: {} not on screen",
        String::from_utf8_lossy(word)
    );
}

#[test]
fn ppu_vbl_nmi() {
    for t in [
        "01-vbl_basics",
        "02-vbl_set_time",
        "03-vbl_clear_time",
        "04-nmi_control",
        "05-nmi_timing",
        "06-suppression",
        "07-nmi_on_timing",
        "08-nmi_off_timing",
        "09-even_odd_frames",
        "10-even_odd_timing",
    ] {
        blargg(&format!("ppu/vbl_nmi/{t}.nes"));
    }
}

#[test]
fn oam_read() {
    blargg("ppu/oam_read.nes");
}

#[test]
fn sprite_hit() {
    for t in [
        "01.basics",
        "02.alignment",
        "03.corners",
        "04.flip",
        "05.left_clip",
        "06.right_edge",
        "07.screen_bottom",
        "08.double_height",
        "09.timing_basics",
        "10.timing_order",
        "11.edge_timing",
    ] {
        on_screen(&format!("ppu/sprite_hit/{t}.nes"), 300, b"PASSED");
    }
}

#[test]
fn cpu_timing() {
    on_screen("cpu/cpu_timing_test.nes", 1200, b"PASSED");
}

#[test]
fn mmc3() {
    // 6-MMC3_alt checks the older MMC3A revision's behaviour, which differs.
    for t in [
        "1-clocking",
        "2-details",
        "3-A12_clocking",
        "4-scanline_timing",
        "5-MMC3",
    ] {
        blargg(&format!("mmc3/{t}.nes"));
    }
}

#[test]
fn instructions_mmc1() {
    // Every official instruction, on an MMC1 board.
    blargg("cpu/official_only.nes");
}

#[test]
fn apu() {
    for t in [
        "1-len_ctr",
        "2-len_table",
        "3-irq_flag",
        "4-jitter",
        "5-len_timing",
        "6-irq_flag_timing",
        "7-dmc_basics",
        "8-dmc_rates",
    ] {
        blargg(&format!("apu/{t}.nes"));
    }
}
