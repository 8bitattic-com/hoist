mod common;
use common::Rom;
use common::module::{Game, check, folder, test_rom};

include!(concat!(env!("OUT_DIR"), "/gb.rs"));

#[test]
fn compiled_code_matches_the_interpreter() {
    common::check(ROMS);
}

#[test]
fn a_module_plays_as_the_interpreter_does() {
    let dir = folder("gb");
    let path = test_rom("gb/blargg/cpu_instrs/cpu_instrs.gb");
    let bios = None;
    let game = Game {
        path,
        bios,
        frames: 1200,
        left: 25,
    };
    check::<hoist_gb::GbRuntime>(&dir, &game);
}
