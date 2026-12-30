mod common;
use common::Rom;
use common::module::{Game, check, folder};

include!(concat!(env!("OUT_DIR"), "/genesis.rs"));

#[test]
fn compiled_code_matches_the_interpreter() {
    common::check(ROMS);
}

#[test]
fn a_module_plays_as_the_interpreter_does() {
    let dir = folder("genesis");
    let path = dir.join("colours.md");
    std::fs::copy(concat!(env!("OUT_DIR"), "/genesis colours"), &path).unwrap();
    let bios = None;
    let game = Game {
        path,
        bios,
        frames: 600,
        left: 0,
    };
    check::<hoist_genesis::GenesisRuntime>(&dir, &game);
}
