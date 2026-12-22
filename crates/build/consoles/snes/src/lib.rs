//! The Super NES / Super Famicom part of the build. The runtime it builds
//! for is `hoist-snes`.
//!
//! - [`discovery`]: finding the game's code from its entry points, labels
//!   and play.
//! - [`codegen`]: writing the game's code as Rust for `hoist_snes::rec`.
//! - [`toolchain`]: [`SnesConsole`], which ties them into the build.

pub mod codegen;
pub mod discovery;
pub mod toolchain;

pub use toolchain::SnesConsole;
