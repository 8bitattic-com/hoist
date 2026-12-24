//! The Game Boy Advance's part of the build: [`hoist_toolchain::Console`].

use hoist_discovery::play::Play;
use hoist_discovery::{CodeMap, Loc};
use hoist_ir::Inst;
use hoist_toolchain::{Console, Generated, Inspection, Plan};
use std::path::Path;

/// Game Boy Advance.
pub struct GbaConsole;

const UNSUPPORTED: &str = "Game Boy Advance games are not supported yet";

impl Console for GbaConsole {
    fn id(&self) -> &'static str {
        "gba"
    }

    fn name(&self) -> &'static str {
        "Game Boy Advance"
    }

    fn detect(&self, rom: &[u8]) -> bool {
        // The start of the logo the BIOS checks, and a byte that is always the same.
        rom.get(4..8) == Some(&[0x24, 0xFF, 0xAE, 0x51]) && rom.get(0xB2) == Some(&0x96)
    }

    fn inspect(&self, _rom: &[u8]) -> Inspection {
        Inspection {
            header: Vec::new(),
            problems: vec![UNSUPPORTED.into()],
        }
    }

    fn runtime(&self) -> &'static str {
        "hoist_gba::GbaRuntime"
    }

    fn discover(
        &self,
        _rom: &[u8],
        _symbols: &[Loc],
        _learned: &[Loc],
        _play: &Play,
    ) -> Result<CodeMap, String> {
        Err(UNSUPPORTED.into())
    }

    fn runs_at<'a>(&self, _rom: &'a [u8]) -> Result<Box<dyn Fn(Loc) -> bool + 'a>, String> {
        Err(UNSUPPORTED.into())
    }

    fn lifter<'a>(&self, _rom: &'a [u8]) -> Result<Box<dyn Fn(Loc) -> Inst + 'a>, String> {
        Err(UNSUPPORTED.into())
    }

    fn generate(&self, _rom: &[u8], _plan: &Plan, _dir: &Path) -> Result<Generated, String> {
        Err(UNSUPPORTED.into())
    }
}
