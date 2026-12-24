//! The Master System / Game Gear part of the build: finding a game's code
//! ([`discovery`]) and writing it as Rust ([`codegen`]). The runtime it builds
//! for is `hoist-sms`.

pub mod codegen;
pub mod discovery;
pub mod toolchain;

pub use toolchain::SmsConsole;
