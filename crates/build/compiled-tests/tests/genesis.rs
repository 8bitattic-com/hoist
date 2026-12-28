mod common;
use common::Rom;

include!(concat!(env!("OUT_DIR"), "/genesis.rs"));

#[test]
fn compiled_code_matches_the_interpreter() {
    common::check(ROMS);
}
