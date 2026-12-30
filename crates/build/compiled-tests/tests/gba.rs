mod common;
use common::Rom;
use common::module::{Game, check, folder, test_rom};

include!(concat!(env!("OUT_DIR"), "/gba.rs"));

#[test]
fn compiled_code_matches_the_interpreter() {
    common::check(ROMS);
}

#[test]
fn a_module_plays_as_the_interpreter_does() {
    let dir = folder("gba");
    let path = test_rom("gba/jsmolka/arm.gba");
    let bios = Some(test_rom("gba/bios/cult-of-gba.bin"));
    let game = Game {
        path,
        bios,
        frames: 400,
        left: 0,
    };
    check::<hoist_gba::GbaRuntime>(&dir, &game);
}
