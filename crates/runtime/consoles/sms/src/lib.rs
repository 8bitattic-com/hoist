//! The Master System / Game Gear runtime every Master System / Game Gear module embeds. The console's part of the
//! build is `hoist-sms-build`. Not written yet.

use hoist_core::{GameCore, Runtime};

/// The Master System / Game Gear runtime, as a game module starts it.
pub struct SmsRuntime;

impl Runtime for SmsRuntime {
    type Program = ();

    fn create(
        _rom: &'static [u8],
        _title: Option<String>,
        _program: Option<()>,
    ) -> Result<Box<dyn GameCore>, String> {
        Err("Master System / Game Gear games are not supported yet".into())
    }
}
