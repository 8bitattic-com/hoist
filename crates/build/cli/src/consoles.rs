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
    fn misses_name_only_places_a_game_can_run_code() {
        let gb = vec![0; 0x1_0000]; // 4 banks
        let mut nes = b"NES\x1a\x04\x00\x40".to_vec(); // MMC3, 8 banks
        nes.resize(16 + 0x1_0000, 0);
        let mut snes = vec![0; 0x1_0000]; // LoROM, 2 banks
        snes[0x7FD5] = 0x20;
        snes[0x7FD7] = 0x06;
        snes[0x7FDC..0x7FE0].copy_from_slice(&[0xFF, 0xFF, 0x00, 0x00]);
        snes[0x7FFC..0x7FFE].copy_from_slice(&[0x00, 0x80]);
        type Case<'a> = (&'a str, &'a [u8], &'a [&'a str], &'a [&'a str]);
        let cases: [Case; 5] = [
            (
                "gb",
                &gb,
                // Some cartridges can switch bank 0's half too.
                &["00:0150", "03:7fff", "02:0150", "ffff:ff80"],
                &[
                    "04:4000",
                    "777:5555",
                    "02:8000",
                    "02:ffffffff",
                    "ffff:4000",
                    "ffff:10000",
                ],
            ),
            (
                "nes",
                &nes,
                &["00:8000", "06:bfff", "07:ffff", "ffff:0200", "ffff:6000"],
                &["08:8000", "06:e000", "00:0200", "00:18000", "ffff:8000"],
            ),
            (
                "snes",
                &snes,
                &[
                    "00:8000",
                    "03:01ffff",
                    "07:808000",
                    "ffff:7e2000",
                    "ffff:000200",
                ],
                &["04:8000", "08:8000", "00:7e2000", "00:1008000", "ffff:8000"],
            ),
            (
                "ps1",
                &[],
                &["00:bfc00000", "ffff:80010000", "ffff:a0"],
                &[
                    "01:bfc00000",
                    "00:80010000",
                    "ffff:bfc00000",
                    "ffff:80010002",
                ],
            ),
            (
                "n64",
                &[],
                &["00:b0001000", "ffff:80000400", "ffff:7f001000"],
                &["01:80000400", "ffff:80000401"],
            ),
        ];
        for (id, rom, good, bad) in cases {
            let console = ALL.into_iter().find(|c| c.id() == id).unwrap();
            let runs_at = console.runs_at(rom).unwrap();
            for (places, expected) in [(good, true), (bad, false)] {
                for place in places {
                    let loc = hoist_core::Loc::parse(place).unwrap();
                    assert_eq!(runs_at(loc), expected, "{id} {place}");
                }
            }
        }
    }

    #[test]
    fn console_ids_are_unique() {
        for (i, a) in ALL.iter().enumerate() {
            assert!(ALL[i + 1..].iter().all(|b| b.id() != a.id()));
        }
    }
}
