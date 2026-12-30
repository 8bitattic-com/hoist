//! The Nintendo 64 runtime every N64 module embeds. Every game runs with
//! the Expansion Pak's 8 MiB, and the console is NTSC or PAL by the
//! cart's region.
//!
//! - [`cart`]: the image's byte order, its header and its boot chip.
//! - [`save`]: the memory the cart saves in; [`pak`]: a controller's.
//! - [`machine`]: the memory map, the MI's interrupts, lazy catch-up of the
//!   devices ([`vi`], [`ai`], [`pi`], [`si`] with the PIF, [`rsp`] with its
//!   vector unit [`vu`] and its [`lanes`], and [`rdp`]), and the boot.
//! - [`cop0`] and [`fpu`]: the CPU's coprocessors, which lifted code calls.
//! - [`cpu`]: the VR4300 (lifted by `hoist-isa-vr4300`), interrupts, and
//!   [`N64`], the interpreter.
//! - [`core`]: the [`GameCore`](hoist_core::GameCore) every module
//!   exposes, and [`N64Runtime`], which starts it.

pub mod ai;
pub mod cart;
pub mod code;
pub mod cop0;
pub mod core;
pub mod cpu;
pub mod fpu;
pub mod lanes;
pub mod machine;
pub mod moved;
pub mod pak;
pub mod pi;
pub mod rdp;
pub mod rec;
pub mod rsp;
pub mod rsp_rec;
pub mod save;
pub mod si;
pub mod vi;
pub mod vu;

pub use crate::core::N64Runtime;
pub use cpu::N64;
