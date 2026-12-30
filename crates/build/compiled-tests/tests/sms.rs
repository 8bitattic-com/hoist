mod common;
use common::Rom;
use common::module::{Game, check, folder, test_rom};

include!(concat!(env!("OUT_DIR"), "/sms.rs"));

#[test]
fn compiled_code_matches_the_interpreter() {
    common::check(ROMS);
}

#[test]
fn a_module_plays_as_the_interpreter_does() {
    let dir = folder("sms");
    let path = test_rom("sms/VDPTEST.sms");
    let bios = None;
    let game = Game {
        path,
        bios,
        frames: 500,
        left: 0,
    };
    check::<hoist_sms::SmsRuntime>(&dir, &game);
}
