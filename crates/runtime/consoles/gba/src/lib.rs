//! The Game Boy Advance runtime every Game Boy Advance module embeds. The console's part of the
//! build is `hoist-gba-build`. Not written yet.

use hoist_core::{GameCore, Runtime};

/// The Game Boy Advance runtime, as a game module starts it.
pub struct GbaRuntime;

impl Runtime for GbaRuntime {
    type Program = ();

    fn create(
        _rom: &'static [u8],
        _title: Option<String>,
        _program: Option<()>,
    ) -> Result<Box<dyn GameCore>, String> {
        Err("Game Boy Advance games are not supported yet".into())
    }
}
