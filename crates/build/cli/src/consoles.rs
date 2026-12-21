//! The consoles this build of the toolchain supports. Adding a console means
//! adding it here (and as a feature of `hoist-module`).

use crate::library::Entry;
use crate::rom::Rom;
use hoist_toolchain::Console;

/// Every supported console.
pub const ALL: [&dyn Console; 5] = [
    &hoist_gb_build::GbConsole,
    &hoist_nes_build::NesConsole,
    &hoist_snes_build::SnesConsole,
    &hoist_ps1_build::Ps1Console,
    &hoist_n64_build::N64Console,
];

/// The console a ROM is for: its library entry's, or else judged from the
/// image itself.
pub fn of(rom: &Rom, entry: Option<&Entry>) -> Result<&'static dyn Console, String> {
    let console = match entry {
        Some(e) => ALL.into_iter().find(|c| c.id() == e.meta.console),
        None => ALL.into_iter().find(|c| c.detect(rom.bytes())),
    };
    console.ok_or_else(|| "not a ROM for any supported console".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_data_is_reported() {
        assert!(of(&Rom::new(vec![0; 64]), None).is_err());
    }

    #[test]
    fn console_ids_are_unique() {
        for (i, a) in ALL.iter().enumerate() {
            assert!(ALL[i + 1..].iter().all(|b| b.id() != a.id()));
        }
    }
}
