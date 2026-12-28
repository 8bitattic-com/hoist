mod common;
use common::{Rom, start};

include!(concat!(env!("OUT_DIR"), "/genesis.rs"));

#[test]
fn compiled_code_matches_the_interpreter() {
    common::check(ROMS);
}
