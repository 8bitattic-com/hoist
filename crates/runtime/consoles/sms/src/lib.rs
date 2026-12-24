//! The Master System and Game Gear runtime every module of their games
//! embeds. The console's part of the build is `hoist-sms-build`.
//!
//! - [`header`]: what a ROM's headers say, and which machine it is for.
//! - [`cart`]: the cartridge: ROM banks, mappers and RAM.
//! - [`cpu`]: the Z80 run loop around the generic IR interpreter: interrupts,
//!   `HALT`, the `EI` delay, and a decode cache.
//! - [`machine`]: the hardware (memory and port maps, [`vdp`], [`psg`],
//!   controllers) and [`Console`], which ties it to the CPU.
//! - [`core`]: the [`GameCore`](hoist_core::GameCore) every module exposes,
//!   and [`SmsRuntime`], which starts it.
//! - [`rec`]: the runtime and dispatcher for compiled game code.

pub mod cart;
pub mod core;
pub mod cpu;
pub mod header;
pub mod machine;
pub mod psg;
pub mod rec;
pub mod vdp;

pub use crate::core::SmsRuntime;
pub use cpu::{Cpu, CpuError};
pub use machine::Console;
