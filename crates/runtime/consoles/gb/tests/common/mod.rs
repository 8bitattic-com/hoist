//! What the test-ROM tests share.

use std::path::PathBuf;

/// Where `scripts/fetch-test-roms.sh` puts the test ROMs, or `HOIST_TEST_ROMS`.
pub fn rom_dir() -> PathBuf {
    std::env::var_os("HOIST_TEST_ROMS")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../../test-roms"))
}

/// A test file's bytes, or `None` (and a note) when it is missing, so the
/// test is skipped.
pub fn read(rel: &str) -> Option<Vec<u8>> {
    let path = rom_dir().join(rel);
    let bytes = std::fs::read(&path).ok();
    if bytes.is_none() {
        eprintln!(
            "skipping: {} not found (run scripts/fetch-test-roms.sh)",
            path.display()
        );
    }
    bytes
}
