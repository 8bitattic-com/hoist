//! Runs third-party CPU test ROMs when they are present.
//!
//! Fetch them with `scripts/fetch-test-roms.sh` (they are not committed).
//! Tests are skipped, with a note, when the ROMs are missing.

mod common;
mod testbench;

use testbench::run_test_rom;

fn check(rel: &str) {
    let Some(rom) = common::read(rel) else {
        return;
    };
    let run = run_test_rom(rom, 4_194_304 * 120);
    assert_eq!(
        run.passed,
        Some(true),
        "{rel}:\n{}\n{:?}",
        run.serial,
        run.error
    );
}

#[test]
fn blargg_cpu_instrs() {
    check("gb/blargg/cpu_instrs/cpu_instrs.gb");
}

#[test]
fn blargg_instr_timing() {
    check("gb/blargg/instr_timing/instr_timing.gb");
}
