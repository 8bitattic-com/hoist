//! The NES / Famicom runtime every NES module embeds. The console's
//! part of the build is `hoist-nes-build`.
//!
//! - [`cart`]: iNES cartridges and mappers; the MMC5 and boards with sound
//!   have files of their own.
//! - [`region`]: NTSC and PAL consoles.
//! - [`ppu`]: the picture chip, and [`palette`], its colours as RGB.
//! - [`apu`]: the sound chip.
//! - [`machine`]: memory map, controllers, OAM DMA and [`Nes`], which ties
//!   them to the 6502 (lifted by `hoist-isa-6502`).
//! - [`core`]: the [`GameCore`](hoist_core::GameCore) every module exposes,
//!   and [`NesRuntime`], which starts it.
//! - [`rec`]: the runtime and dispatcher for compiled game code.

pub mod apu;
pub mod cart;
pub mod core;
pub mod machine;
mod mmc5;
mod namco;
pub mod palette;
pub mod ppu;
pub mod rec;
pub mod region;
mod sunsoft;
mod vrc;

pub use crate::core::NesRuntime;
pub use machine::Nes;
