//! What the test-ROM tests share.

#![allow(dead_code)]

use hoist_gb::header::Header;
use hoist_gb::machine::Machine;
use hoist_gb::mbc::Cartridge;
use hoist_gb::ppu;
use hoist_gb::{Cpu, GameBoy, Model};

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

/// A reference image as hoist shows it. Test suites take their screenshots
/// with plain colours: four greys on the Game Boy, and each 5-bit channel
/// scaled to 8 bits on the Game Boy Color.
pub fn as_shown(reference: Vec<[u8; 3]>, model: Model) -> Vec<[u8; 3]> {
    reference
        .into_iter()
        .map(|p| match model {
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
    let want = as_shown(hoist_test_roms::read_png(reference_png).0, gb.model);
    gb.framebuffer()
        .chunks(4)
        .zip(want)
        .filter(|(a, b)| a[..3] != b[..])
        .count()
}
