//! The Game Boy Advance part of the build. The runtime it builds for is `hoist-gba`.
//! Not written yet: it only recognises ROMs.

pub mod toolchain;

pub use toolchain::GbaConsole;
