//! The Mega Drive / Genesis runtime every Mega Drive / Genesis module
//! embeds. The console's part of the build is `hoist-genesis-build`.

pub mod cart;
mod core;
pub mod cpu;
mod eeprom;
pub mod machine;
pub mod pads;
mod psg;
pub mod rec;
mod sound;
mod vdp;
mod ym2612;
mod z80;

pub use self::core::{GenesisCore, GenesisRuntime};
pub use machine::Genesis;
