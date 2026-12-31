//! The PlayStation runtime every PS1 module embeds. The console's part of
//! the build is `hoist-ps1-build`. The console is NTSC or PAL, by the
//! disc's region.
//!
//! - [`disc`]: the game's discs: their tables of contents, where their
//!   sectors come from (the host, or an image), and the boot pack a module
//!   embeds (the BIOS and what it knows of the discs).
//! - [`machine`]: memory map, interrupts, DMA, and lazy catch-up of the
//!   devices: [`gpu`] (which draws with [`draw`]), [`gte`], [`cdrom`], [`spu`], [`mdec`], [`timers`]
//!   and [`sio`] (controller and memory card).
//! - [`cpu`]: the R3000A (lifted by `hoist-isa-r3000`) at the console's
//!   costs, interrupts, and [`Ps1`], the interpreter.
//! - [`core`]: the [`GameCore`](hoist_core::GameCore) every module exposes,
//!   and [`Ps1Runtime`], which starts it.
//! - [`rec`]: the runtime and dispatcher for compiled game code.

pub mod cdrom;
pub mod core;
pub mod cpu;
pub mod disc;
pub mod draw;
pub mod gpu;
pub mod gte;
pub mod machine;
pub mod mdec;
mod multitap;
pub mod rec;
pub mod sio;
pub mod spu;
pub mod timers;

pub use crate::core::Ps1Runtime;
pub use cpu::Ps1;
