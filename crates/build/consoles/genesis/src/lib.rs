//! The Mega Drive / Genesis part of the build. The runtime it builds for is `hoist-genesis`.
//! Not written yet: it only recognises ROMs.

pub mod toolchain;

pub use toolchain::GenesisConsole;
