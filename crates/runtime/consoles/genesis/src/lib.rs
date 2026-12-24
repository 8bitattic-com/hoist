//! The Mega Drive / Genesis runtime every Mega Drive / Genesis module embeds. The console's part of the
//! build is `hoist-genesis-build`. Not written yet.

use hoist_core::{GameCore, Runtime};

/// The Mega Drive / Genesis runtime, as a game module starts it.
pub struct GenesisRuntime;

impl Runtime for GenesisRuntime {
    type Program = ();

    fn create(
        _rom: &'static [u8],
        _title: Option<String>,
        _program: Option<()>,
    ) -> Result<Box<dyn GameCore>, String> {
        Err("Mega Drive / Genesis games are not supported yet".into())
    }
}
