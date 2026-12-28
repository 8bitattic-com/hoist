//! Finds the free test ROMs, which `scripts/fetch-test-roms.sh` downloads
//! (they are not committed). A test whose ROMs are missing fails, saying what
//! to run: skipped, it would look as if it had passed.
//!
//! Paths are relative to the test ROMs' folder, so start with the console's
//! id: `gb/dmg-acid2/dmg-acid2.gb`.

use std::path::{Path, PathBuf};

/// The test ROMs' folder: `HOIST_TEST_ROMS`, or `test-roms` in the repository.
pub fn dir() -> PathBuf {
    std::env::var_os("HOIST_TEST_ROMS").map_or_else(
        || Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../test-roms"),
        PathBuf::from,
    )
}

/// What to say when `path` isn't there.
pub fn missing(path: &str) -> String {
    let console = path.split('/').next().unwrap_or_default();
    format!(
        "no {path} in {}: run scripts/fetch-test-roms.sh {console}",
        dir().display()
    )
}

/// A test file's bytes.
#[track_caller]
pub fn read(path: &str) -> Vec<u8> {
    std::fs::read(dir().join(path)).unwrap_or_else(|_| panic!("{}", missing(path)))
}

/// A folder of tests, with something in it.
#[track_caller]
pub fn folder(path: &str) -> PathBuf {
    let folder = dir().join(path);
    let filled = std::fs::read_dir(&folder).is_ok_and(|mut files| files.next().is_some());
    assert!(filled, "{}", missing(path));
    folder
}
