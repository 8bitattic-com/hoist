//! The Mega Drive / Genesis part of the build: finding a game's code, and
//! compiling it. The runtime it builds for is `hoist-genesis`.

pub mod codegen;
pub mod discovery;
pub mod toolchain;

pub use toolchain::GenesisConsole;
