mod common;
use common::Rom;
use common::module::{Game, check, folder, test_rom};

include!(concat!(env!("OUT_DIR"), "/nes.rs"));

#[test]
fn compiled_code_matches_the_interpreter() {
    common::check(ROMS);
}

#[test]
fn a_module_plays_as_the_interpreter_does() {
    let dir = folder("nes");
    let path = test_rom("nes/cpu/official_only.nes");
    let bios = None;
    let game = Game {
        path,
        bios,
        frames: 1500,
        left: 4,
    };
    check::<hoist_nes::NesRuntime>(&dir, &game);
}
