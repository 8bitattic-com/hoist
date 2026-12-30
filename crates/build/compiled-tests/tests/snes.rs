mod common;
use common::Rom;
use common::module::{Game, check, folder, test_rom};

include!(concat!(env!("OUT_DIR"), "/snes.rs"));

#[test]
fn compiled_code_matches_the_interpreter() {
    common::check(ROMS);
}

#[test]
fn a_module_plays_as_the_interpreter_does() {
    let dir = folder("snes");
    let path = test_rom("snes/cputest-full.sfc");
    let bios = None;
    let game = Game {
        path,
        bios,
        frames: 400,
        left: 2,
    };
    check::<hoist_snes::SnesRuntime>(&dir, &game);
}
