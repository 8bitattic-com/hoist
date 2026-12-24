//! The Master System / Game Gear's part of the build: [`hoist_toolchain::Console`].

use hoist_discovery::play::Play;
use hoist_discovery::{CodeMap, Loc};
use hoist_ir::Inst;
use hoist_toolchain::{Console, Generated, Inspection, Plan};
use std::path::Path;

/// Master System / Game Gear.
pub struct SmsConsole;

const UNSUPPORTED: &str = "Master System / Game Gear games are not supported yet";

impl Console for SmsConsole {
    fn id(&self) -> &'static str {
        "sms"
    }

    fn name(&self) -> &'static str {
        "Master System / Game Gear"
    }

    fn detect(&self, rom: &[u8]) -> bool {
        // Where the header can be, by the ROM's size. Some games have none.
        [0x1FF0, 0x3FF0, 0x7FF0]
            .iter()
            .any(|&at| rom.get(at..at + 8) == Some(b"TMR SEGA"))
    }

    fn inspect(&self, _rom: &[u8]) -> Inspection {
        Inspection {
            header: Vec::new(),
            problems: vec![UNSUPPORTED.into()],
        }
    }

    fn runtime(&self) -> &'static str {
        "hoist_sms::SmsRuntime"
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
