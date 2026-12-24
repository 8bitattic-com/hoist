//! The Master System / Game Gear part of the build. The runtime it builds for is `hoist-sms`.
//! Not written yet: it only recognises ROMs.

pub mod toolchain;

pub use toolchain::SmsConsole;
