//! What the test-ROM tests share.

#![allow(dead_code)]

use hoist_gb::header::Header;
use hoist_gb::machine::Machine;
use hoist_gb::mbc::Cartridge;
use hoist_gb::ppu;
use hoist_gb::{Cpu, GameBoy, Model};
use std::path::PathBuf;

/// Where `scripts/fetch-test-roms.sh` puts the test ROMs, or `HOIST_TEST_ROMS`.
pub fn rom_dir() -> PathBuf {
    std::env::var_os("HOIST_TEST_ROMS")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../../test-roms"))
}

/// A test file's bytes, or `None` (and a note) when it is missing, so the
/// test is skipped.
pub fn read(rel: &str) -> Option<Vec<u8>> {
    let path = rom_dir().join(rel);
    let bytes = std::fs::read(&path).ok();
    if bytes.is_none() {
        eprintln!(
            "skipping: {} not found (run scripts/fetch-test-roms.sh)",
            path.display()
        );
    }
    bytes
}

/// Power on `rom` as its header asks, or as a Game Boy when `dmg` is set:
/// some Game Boy tests are marked as colour-compatible but test the Game
/// Boy's behaviour.
pub fn boot(rom: &[u8], dmg: bool) -> GameBoy {
    let gb = GameBoy::new(rom).expect("test ROM header");
    if !dmg || gb.model == Model::Dmg {
        return gb;
    }
    let header = Header::parse(rom).unwrap();
    let cart = Cartridge::new(rom, &header);
    GameBoy {
        cpu: Cpu::post_boot_dmg(),
        machine: Machine::new(cart, Model::Dmg),
        model: Model::Dmg,
        header,
    }
}

/// A reference image's pixels as RGB.
pub fn reference_rgb(png_bytes: &[u8]) -> Vec<u8> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(png_bytes));
    // Expand palettes and low bit depths to 8-bit samples.
    decoder.set_transformations(png::Transformations::EXPAND);
    let mut reader = decoder.read_info().unwrap();
    let mut buf = vec![0; reader.output_buffer_size().unwrap()];
    let frame = reader.next_frame(&mut buf).unwrap();
    let channels = frame.color_type.samples();
    buf[..frame.buffer_size()]
        .chunks(channels)
        .flat_map(|px| {
            if channels < 3 {
                [px[0]; 3]
            } else {
                [px[0], px[1], px[2]]
            }
        })
        .collect()
}

/// A reference image as hoist shows it. Test suites take their screenshots
/// with plain colours: four greys on the Game Boy, and each 5-bit channel
/// scaled to 8 bits on the Game Boy Color.
pub fn as_shown(reference: Vec<u8>, model: Model) -> Vec<u8> {
    reference
        .chunks(3)
        .flat_map(|p| match model {
            Model::Dmg => ppu::DMG_SHADES[3 - (p[0] / 0x55) as usize],
            Model::Cgb => {
                let c = |v: u8| (v >> 3) as u16;
                ppu::cgb_rgb(c(p[0]), c(p[1]), c(p[2]))
            }
        })
        .collect()
}

/// How many pixels of the screen differ from a reference image.
pub fn pixels_differing(gb: &GameBoy, reference_png: &[u8]) -> usize {
    let want = as_shown(reference_rgb(reference_png), gb.model);
    gb.framebuffer()
        .chunks(4)
        .zip(want.chunks(3))
        .filter(|(a, b)| a[..3] != b[..])
        .count()
}
