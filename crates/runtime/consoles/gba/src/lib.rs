//! The Game Boy Advance runtime every Game Boy Advance module embeds. The
//! console's part of the build is `hoist-gba-build`.
//!
//! - [`pack`]: the image a module embeds: the console's BIOS, which runs as
//!   it does on the console, and the game's ROM.
//! - [`machine`]: the memory map and what each access costs, registers,
//!   interrupts, the transfers of [`dma`], and when the other devices run:
//!   [`ppu`] (picture), [`apu`] (sound), [`timers`] and [`sio`] (the serial
//!   port).
//! - [`cart`]: the ROM, the memory that saves, and [`rtc`], the clock some
//!   cartridges have.
//! - [`cpu`]: interrupts, and [`Gba`], the interpreter of the ARM7TDMI
//!   (lifted by `hoist-isa-arm7tdmi`).
//! - [`core`]: the [`GameCore`](hoist_core::GameCore) every module exposes,
//!   and [`GbaRuntime`], which starts it.
//! - [`rec`]: the runtime and dispatcher for compiled game code.

pub mod apu;
pub mod cart;
pub mod core;
pub mod cpu;
pub mod dma;
pub mod machine;
pub mod pack;
pub mod ppu;
pub mod rec;
pub mod rtc;
pub mod sio;
pub mod timers;

pub use crate::core::GbaRuntime;
pub use cpu::Gba;
