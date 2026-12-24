//! The Mega Drive / Genesis's part of the build: [`hoist_toolchain::Console`].

use hoist_discovery::play::Play;
use hoist_discovery::{CodeMap, Loc};
use hoist_ir::Inst;
use hoist_toolchain::{Console, Generated, Inspection, Plan};
use std::path::Path;

/// Mega Drive / Genesis.
pub struct GenesisConsole;

const UNSUPPORTED: &str = "Mega Drive / Genesis games are not supported yet";

impl Console for GenesisConsole {
    fn id(&self) -> &'static str {
        "genesis"
    }

    fn name(&self) -> &'static str {
        "Mega Drive / Genesis"
    }

    fn detect(&self, rom: &[u8]) -> bool {
        rom.get(0x100..0x104) == Some(b"SEGA") || rom.get(0x101..0x105) == Some(b"SEGA")
    }

    fn inspect(&self, _rom: &[u8]) -> Inspection {
        Inspection {
            header: Vec::new(),
            problems: vec![UNSUPPORTED.into()],
        }
    }

    fn runtime(&self) -> &'static str {
        "hoist_genesis::GenesisRuntime"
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
