//! The Game Boy / Game Boy Color runtime every Game Boy module embeds. The
//! console's part of the build is `hoist-gb-build`.
//!
//! - [`header`]: cartridge header parsing.
//! - [`cpu`]: the SM83 run loop around the generic IR interpreter: interrupt
//!   dispatch, HALT, the `EI` delay, and a decode cache.
//! - [`machine`]: the full hardware (memory map, [`mbc`], [`ppu`], [`apu`],
//!   timer, joypad, serial, DMA) and [`GameBoy`], which ties it to the CPU.
//! - [`core`]: the [`GameCore`](hoist_core::GameCore) every module exposes,
//!   and [`GbRuntime`], which starts it.
//! - [`rec`]: the runtime and dispatcher for compiled game code.

pub mod apu;
pub mod core;
pub mod cpu;
pub mod header;
pub mod machine;
pub mod mbc;
pub mod ppu;
pub mod rec;

pub use crate::core::GbRuntime;
pub use cpu::{Cpu, CpuError, GbBus};
pub use machine::{GameBoy, Model};
