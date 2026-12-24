//! The Game Boy Advance's part of the build: finding a game's code and the
//! BIOS's ([`discovery`]), writing it as Rust ([`codegen`]), and tying both
//! to the shared pipeline ([`toolchain`]). The runtime is `hoist-gba`.

mod blocks;
mod codegen;
mod discovery;
mod toolchain;

pub use toolchain::GbaConsole;
