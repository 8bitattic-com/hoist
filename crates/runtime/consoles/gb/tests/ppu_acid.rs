//! dmg-acid2 and cgb-acid2: PPU rendering checked pixel by pixel against the
//! reference images. Fetch the ROMs with `scripts/fetch-test-roms.sh`.

mod common;

use hoist_gb::Model;

fn check(name: &str, reference: &str, model: Model) {
    let (Some(rom), Some(reference)) = (common::read(name), common::read(reference)) else {
        return;
    };
    let mut gb = common::boot(&rom, false);
    assert_eq!(
        gb.model, model,
        "{name} runs on the model its header asks for"
    );
    for _ in 0..60 {
        gb.run_frame().unwrap();
    }
    let wrong = common::pixels_differing(&gb, &reference);
    assert_eq!(wrong, 0, "{name}: {wrong} pixels differ from the reference");
}

#[test]
fn dmg_acid2() {
    check(
        "gb/dmg-acid2/dmg-acid2.gb",
        "gb/dmg-acid2/dmg-acid2-dmg.png",
        Model::Dmg,
    );
}

#[test]
fn cgb_acid2() {
    check(
        "gb/cgb-acid2/cgb-acid2.gbc",
        "gb/cgb-acid2/cgb-acid2.png",
        Model::Cgb,
    );
}
