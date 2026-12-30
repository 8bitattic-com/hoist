mod common;
use common::Rom;
use common::module::{Game, check, folder, test_rom};

include!(concat!(env!("OUT_DIR"), "/n64.rs"));

#[test]
fn compiled_code_matches_the_interpreter() {
    common::check(ROMS);
}

#[test]
fn a_module_plays_as_the_interpreter_does() {
    let dir = folder("n64");
    let path = test_rom(
        "n64/RDP/32BPP/Triangle/Rotate/FillTriangle/LeftMajorTriangle320x240/RotateLeftMajorTriangle32BPP320X240.N64",
    );
    let bios = None;
    let game = Game {
        path,
        bios,
        frames: 60,
        left: 0,
    };
    check::<hoist_n64::N64Runtime>(&dir, &game);
}
