//! The Super NES / Super Famicom runtime every SNES module embeds. The
//! console's part of the build is `hoist-snes-build`.
//!
//! - [`cart`]: the cartridge: its header, ROM and save RAM.
//! - [`ppu`]: the picture chip, drawn a line at a time.
//! - [`apu`]: the sound unit: the SPC700 and its DSP.
//! - [`cpu`]: the 65816 (lifted by `hoist-isa-65816`) at the console's clock.
//! - [`machine`]: memory map, CPU registers, DMA and HDMA, and [`Snes`],
//!   which ties them to the CPU.
//! - [`core`]: the [`GameCore`](hoist_core::GameCore) every module exposes,
//!   and [`SnesRuntime`], which starts it.
//! - [`rec`]: the runtime and dispatcher for compiled game code.

pub mod apu;
pub mod cart;
pub mod core;
pub mod cpu;
pub mod machine;
pub mod ppu;
pub mod rec;

pub use crate::core::SnesRuntime;
pub use machine::Snes;
